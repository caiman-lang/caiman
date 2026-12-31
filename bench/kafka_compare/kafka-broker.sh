#!/bin/sh
# Container entrypoint for Apache Kafka 4.x, lane 014. Same flags as caiman-broker.sh:
#   kafka-broker.sh --data-dir D --port P --policy fsync|none [--window-ms W]
# KAFKA_PARTITIONS (default 1) sets num.partitions of the auto-created topic "events".
# Stock Kafka JVM flags (kafka-run-class.sh) with a fixed 1 GB heap; the GC log goes to /var/tmp/kafka-gc.log.
# READY is printed after the broker logs "Kafka Server started" and the topic "events" exists.
set -eu
data_dir=""
port=""
policy="none"
while [ $# -gt 0 ]; do
    case "$1" in
        --data-dir) data_dir="${2:-}"; shift 2 ;;
        --port) port="${2:-}"; shift 2 ;;
        --policy) policy="${2:-}"; shift 2 ;;
        --window-ms) shift 2 ;;
        *) echo "kafka-broker: unknown argument: $1" >&2; exit 64 ;;
    esac
done
[ -n "$data_dir" ] && [ -n "$port" ] || { echo "usage: kafka-broker --data-dir DIR --port PORT [--policy fsync|none]" >&2; exit 64; }
case "$policy" in none|fsync) ;; *) echo "kafka-broker: unknown policy: $policy" >&2; exit 64 ;; esac
mkdir -p "$data_dir"
K=/opt/kafka
CONF=/var/tmp/kafka-server.properties
FLUSH=""
[ "$policy" = fsync ] && FLUSH="log.flush.interval.messages=1"
cat > "$CONF" <<PROP
process.roles=broker,controller
node.id=1
controller.quorum.voters=1@localhost:9093
listeners=PLAINTEXT://:$port,CONTROLLER://:9093
advertised.listeners=PLAINTEXT://cbench-broker:$port
inter.broker.listener.name=PLAINTEXT
controller.listener.names=CONTROLLER
listener.security.protocol.map=CONTROLLER:PLAINTEXT,PLAINTEXT:PLAINTEXT
log.dirs=$data_dir
num.partitions=${KAFKA_PARTITIONS:-1}
auto.create.topics.enable=false
offsets.topic.replication.factor=1
share.coordinator.state.topic.replication.factor=1
share.coordinator.state.topic.min.isr=1
transaction.state.log.replication.factor=1
transaction.state.log.min.isr=1
min.insync.replicas=1
default.replication.factor=1
log.segment.bytes=268435456
log.retention.bytes=1073741824
log.retention.ms=-1
log.retention.check.interval.ms=1000
$FLUSH
PROP
CP="$K/libs/*"
JVM="-server -XX:+UseG1GC -XX:MaxGCPauseMillis=20 -XX:InitiatingHeapOccupancyPercent=35 -XX:+ExplicitGCInvokesConcurrent -XX:MaxInlineLevel=15 -Xms1g -Xmx1g -Xlog:gc*:file=/var/tmp/kafka-gc.log:time,tags -Dlog4j2.configurationFile=$K/config/log4j2.yaml -Dkafka.logs.dir=/var/tmp/kafka-logs"
java $JVM -cp "$CP" kafka.tools.StorageTool format -t "$(java -cp "$CP" kafka.tools.StorageTool random-uuid)" -c "$CONF" --ignore-formatted >/var/tmp/kafka-format.log 2>&1 \
    || { cat /var/tmp/kafka-format.log >&2; exit 1; }
# One pipe, one blocking read per log line: READY at the first "Kafka Server started".
exec java $JVM -cp "$CP" kafka.Kafka "$CONF" 2>&1 | while IFS= read -r line; do
    echo "$line"
    case "$line" in
        *"Kafka Server started"*)
            # loadgen2 sends no Metadata request, so the topic is created here (rf 1) before READY.
            java -cp "$CP" -Dlog4j2.configurationFile=$K/config/log4j2.yaml org.apache.kafka.tools.TopicCommand \
                --bootstrap-server "localhost:$port" --create --topic events --partitions "${KAFKA_PARTITIONS:-1}" \
                --replication-factor 1 </dev/null >/var/tmp/kafka-topic.log 2>&1 || { echo "topic create failed"; cat /var/tmp/kafka-topic.log; exit 1; }
            echo READY ;;
    esac
done
