# Data infrastructure vision (draft)

Status: current
Area: design
Covers: broker/broker.cm, runtime

**Status:** architect's decision, round 11 (2026-10-10). This is the long-term end goal, not a v1 scope item. It states what the language must support, what must be decided now, and how we would stage the work.

## 1. Verdict

Building replacements for Kafka, Spark, and similar systems in this language is feasible as a long-term goal. It is not feasible as a v1 goal, and it can't be done by a small team in one step.

The JVM dominates this space mostly for reasons that aren't technical: a large ecosystem, mature operations tooling, and a large hiring pool. The technical argument for the JVM is weaker than the adoption argument. Our technical argument is specific: predictable memory and latency without a garbage collector, startup in milliseconds, and typed effects that make distributed behaviour testable. Those are real advantages for these systems, but only if the benchmarks confirm them and the ecosystem gap is bridged through protocols and Arrow, not through connectors.

**Stage honestly:** the Kafka replacement is the realistic first target, because the broker is already planned. A stream processor is the second. A batch and SQL engine comes third, and it's the largest.

## 2. Why the JVM has the lead, and where we can differ

**What the JVM has:** a large ecosystem, mature connectors (the owner said earlier this doesn't matter to us, and the wire-protocol strategy avoids needing them), operational tooling that operators already know, and a large hiring pool.

**Where the JVM is hard for these systems.** Operators of large JVM data systems routinely tune garbage collection and off-heap memory. This is widely documented, though I haven't measured how large the cost is for each system (unverified). Pauses and memory headroom are the two costs we can plausibly remove.

**Where we can differ, if measured:**
- Predictable memory without a collector, which matters for large in-memory state.
- Startup in milliseconds, which matters for workers that scale up and down.
- Typed effects, so a distributed behaviour (a partition, a slow disk, a lost message) can be injected and replayed in the simulator.

**Where we are behind and will stay behind for a long time:** the ecosystem, the maturity of query optimizers, and years of production hardening.

## 3. Component map

| Component | Replaces | Built on | Stage |
|---|---|---|---|
| Log broker, Kafka wire subset | Kafka brokers | Runtime, segments, Kafka protocol library | v1 (single node) |
| Replicated broker | Kafka replication and controller | Consensus library (Raft), simulator | v1.5 |
| Transactions and exactly-once sinks | Kafka transactions | Idempotent producers, transactional log | v1.5 |
| Stream processing with checkpoints | Flink | Riverflows, channels, state on disk, checkpoint barriers | v2 |
| Columnar engine, single node | Spark on one machine | Arrow-compatible columns, vectorized operators | v2 |
| Distributed batch and SQL | Spark cluster mode | Network shuffle, recomputation, SQL subset | v3 |
| Python and JVM interop | PySpark, UDFs | Arrow IPC to worker processes, Arrow C Data Interface | v3 |
| Object-store storage | HDFS | Object-store client library | v3 |

**Not planned:** Kafka Connect and Spark connectors (the owner decided these are not wanted), a distributed filesystem (object storage is the commodity answer), and a new scheduler (Kubernetes integration instead).

## 4. Architectural decisions to make now

These are the seams. Changing them later means changing data formats, the IR, the ABI, or the simulator, which is the seam rule's test. Each one gets a test.

**D-A. Plans are data. Code ships as one binary.**
Spark and Flink ship user functions across the network. That's where much of their complexity and failure modes come from, because serialized closures must be versioned and compatible across nodes. Our decision: a job is a plan described as data, built from library operators. Every node runs the same binary, so user code is compiled in. Dynamic UDFs (for example in Python) run in a separate worker, over Arrow IPC.
- *Why now:* the IR and the serialization format depend on it.
- *Consequence:* no closure shipping. Deployment is one image, as with Kubernetes workloads.

**D-B. The simulator models many nodes and partitions from v1.**
Distributed bugs need a network that can partition, delay, duplicate, and reorder messages, and a clock that can skew. A single-node simulator can't find them.
- *Why now:* the Net handler becomes per-node. Retrofitting that changes every test.
- *Test:* a seeded run with three nodes and a partition reproduces the same trace hash.

**D-C. Columns are Arrow-compatible, and the value-layout review moves up.**
The value-layout review (round 4) was planned before the core calculus. The columnar engine depends on it too. Promote it: it's now a prerequisite for the core calculus, not a later step.
- *Why now:* column layout is a data format, and changing it later breaks every stored segment and every exchange with other tools.

**D-D. Serialized data carries a schema version.**
`Encode` and `Decode` (derived, see docs/design/AUTOMATED_DECISIONS.md C5) include a schema identifier. Interface files track the schema, and `api-diff` checks changes. Readers handle older versions, and writers can't silently change a format.
- *Why now:* the segment format, the wire messages, and the stored state all need it.

**D-E. Time is an effect, and ordering doesn't assume wall clocks.**
Distributed systems order events with logical clocks (for example hybrid logical clocks). The `Clock` effect already exists. The rule: no code may order events by wall-clock time without a declared clock source.
- *Why now:* it's a rule in the effect design, and it has to be in the core calculus.

**D-F. The cluster fault model is part of the failure model.**
docs/design/FAILURE_MODEL.md covers single-node faults. Add: node loss, network partition, a slow node (gray failure), clock skew, and duplicate or reordered messages. Each one gets a simulator test.

**D-G. Consensus is a library, not a language feature.**
Raft or another consensus protocol is a library over the core primitives, tested with the simulator and a conformance suite. This is consistent with the axis: consensus is an algorithm with policy choices, and it doesn't need a checker rule. Its safety depends on D-B, D-E, and the fault model.

**D-H. Exactly-once is a library property, not a language promise.**
It's built from idempotent writes, a transactional log, and checkpointed offsets. The language makes it checkable (`Idempotent` marker, typed transactions), but it doesn't provide it by magic.

## 5. Roadmap, with exit criteria

Each stage ships something usable, so we can stop at any stage and still have value.

| Stage | Product | Exit criteria |
|---|---|---|
| **S0 (v1)** | Single-node Kafka-compatible broker, consumer groups, core language, simulator | Stock Kafka clients pass the subset. Simulator finds seeded bugs. Benchmark vs Kafka on 2, 8, and 40 vCPU. |
| **S1 (v1.5)** | Replicated broker (Raft), transactions | Simulator partition tests pass under a fixed seed set. Jepsen-style checks against the real binary. Kafka client version range stated and tested. |
| **S2 (v2)** | Checkpointed stream processing, Kafka in and out, exactly-once | Same workload, same hardware, compared to Flink. Recovery tested by killing nodes in simulation and on real hardware. |
| **S3 (v2 to v3)** | Single-node columnar engine: filter, project, aggregate, join, Parquet read and write | A subset of TPC-H runs on the same hardware as Spark on one node. Results reported honestly, including losses. |
| **S4 (v3)** | Distributed batch, SQL subset, Python UDFs over Arrow | Distributed TPC-H subset runs on a cluster. Recovery by recomputation tested under node loss. |
| **S5 (later)** | Scheduler integration, multi-tenant governance | Operated under Kubernetes. Governance rules enforced by the compliance design. |

**Honest sizing:** S0 and S1 are a realistic horizon for a small team. S3 and S4 need a much larger team. I haven't estimated the team size, because I don't have a reliable basis for the number. Spark is the work of a very large contributor base over more than a decade (verify the figures before quoting them).

## 6. Risks

1. **Scope.** Spark's value is its optimizer, its connectors, and its SQL coverage. We won't match them soon. The honest claim is "a Spark-class engine for a subset", not "a Spark replacement".
2. **Benchmarks may not show the advantage.** The JVM with its JIT is fast on throughput. The advantage must be shown on footprint, tail latency, and startup, and the stage exits must test that.
3. **SQL is a big surface.** Stage S4 uses a subset. The subset has to be declared, and users must know what's missing.
4. **Python UDF speed.** Crossing the process boundary costs time. Document it, and benchmark the Arrow path.
5. **Ecosystem.** Clients, drivers, and tools that users expect from Kafka and Spark won't exist at first. Wire compatibility covers the most important ones.
6. **Stopping is a valid outcome.** Each stage is a product. If S1 is the limit, the language still has a replicated broker that is tested in simulation.

## 7. Decisions for the owner

I've decided on the architecture and staging. The owner decisions left are:
- **Team and budget.** The roadmap's horizon depends on them.
- **Whether S2 and beyond are commitments, or options after S1.** My recommendation: options, reviewed after S1 benchmarks.

## 8. Documents to update

- **docs/design/ARCHITECTURE.md §1 (end goal):** add the data infrastructure goal as the long-term destination.
- **docs/plans/BUILD_PLAN.md:** the value-layout review moves before the core calculus (D-C). The simulator plan (Phase 1f) includes multi-node partitions (D-B).
- **docs/design/FAILURE_MODEL.md:** cluster-level faults (D-F).
