// Baseline B2: the keyed event-stream rules of docs/spec/STREAM_TWIN_SPEC.md in plain Java.
// java.base only, one application thread. Usage: java -cp DIR Twin FILE [MAX_KEYS]

import java.io.BufferedOutputStream;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.util.HashMap;
import java.util.Iterator;
import java.util.Map;

public final class Twin {
    static final long WINDOW_MS = 60_000;
    static final long BUCKET_MS = 10_000;
    static final long LATENESS_MS = 60_000;
    static final long IDLE_MS = 600_000;
    static final long MAX_AHEAD_MS = 3_600_000;
    static final long VEL_N = 5;
    static final long OUT_MIN_EVENTS = 5;
    static final long OUT_MIN_AMOUNT = 20_000;
    static final long OUT_FACTOR = 5;
    static final long COOLDOWN_MS = 60_000;
    static final long THRESHOLD = 50;
    static final long VEL_WEIGHT = 60;
    static final long OUT_WEIGHT = 50;

    static final int N_BUCKETS = (int) (WINDOW_MS / BUCKET_MS);
    static final int RING_LEN = N_BUCKETS + (int) ((LATENESS_MS + BUCKET_MS - 1) / BUCKET_MS) + 1;

    static final int MAX_LINE = 256;
    static final long MAX_TS = (1L << 42) - 1;
    static final long MAX_AMOUNT = 1L << 40;
    static final long MAX_KEY = 1L << 62;
    static final long SAT = 1L << 62;
    static final long NO_ALERT_SINCE = 1L << 60;

    static final class Rec {
        long lastTs;
        boolean hasAlert;
        long lastAlert;
        long count;
        long sum;
        final long[] ringId = new long[RING_LEN];
        final long[] ringCount = new long[RING_LEN];
        final long[] ringSum = new long[RING_LEN];

        Rec() {
            java.util.Arrays.fill(ringId, -1L);
        }
    }

    final int maxKeys;
    final long sweepEvery;
    boolean haveMax;
    long maxTs;
    long sinceSweep;
    final HashMap<Long, Rec> table = new HashMap<>();
    long read, applied, late, future, bad, refused, evicted, sweeps, alerts, saturated;
    final PrintStream out;

    Twin(int maxKeys, PrintStream out) {
        this.maxKeys = maxKeys;
        this.sweepEvery = maxKeys;
        this.out = out;
    }

    long satAdd(long a, long b) {
        a = Math.min(a, SAT);
        b = Math.min(b, SAT);
        long r = a + b; // at most 2^63, which wraps to a negative number
        if (r < 0 || r > SAT) {
            saturated++;
            return SAT;
        }
        return r;
    }

    long satMul(long a, long b) {
        a = Math.min(a, SAT);
        b = Math.min(b, SAT);
        long hi = Math.multiplyHigh(a, b);
        long lo = a * b;
        if (hi != 0 || lo < 0 || lo > SAT) {
            saturated++;
            return SAT;
        }
        return lo;
    }

    void sweep() {
        if (haveMax) {
            long w = maxTs - LATENESS_MS;
            Iterator<Map.Entry<Long, Rec>> it = table.entrySet().iterator();
            while (it.hasNext()) {
                if (it.next().getValue().lastTs + IDLE_MS < w) {
                    it.remove();
                    evicted++;
                }
            }
        }
        sweeps++;
        sinceSweep = 0;
    }

    // parses a field of 1 to 18 digits; returns -1 when it is not one
    static long field(byte[] b, int from, int to) {
        if (to <= from || to - from > 18) {
            return -1;
        }
        long v = 0;
        for (int i = from; i < to; i++) {
            int d = b[i] - '0';
            if (d < 0 || d > 9) {
                return -1;
            }
            v = v * 10 + d;
        }
        return v;
    }

    // len is the number of octets of the body seen, kept or not; b holds the first min(len, MAX_LINE + 1)
    void line(byte[] b, int len) {
        if (sinceSweep >= sweepEvery) {
            sweep();
        }
        sinceSweep++;
        read++;
        long key = -1, ts = -1, amount = -1;
        if (len <= MAX_LINE) {
            int end = len;
            if (end > 0 && b[end - 1] == '\r') {
                end--;
            }
            int c1 = -1, c2 = -1;
            for (int i = 0; i < end; i++) {
                if (b[i] == ',') {
                    if (c1 < 0) {
                        c1 = i;
                    } else if (c2 < 0) {
                        c2 = i;
                    } else {
                        c1 = -2;
                        break;
                    }
                }
            }
            if (c1 >= 0 && c2 >= 0) {
                key = field(b, 0, c1);
                ts = field(b, c1 + 1, c2);
                amount = field(b, c2 + 1, end);
            }
        }
        if (key < 0 || ts < 0 || amount < 0) {
            bad++;
            return;
        }
        if (key > MAX_KEY || ts > MAX_TS || amount > MAX_AMOUNT) {
            bad++;
            return;
        }
        if (haveMax && ts > maxTs + MAX_AHEAD_MS) {
            future++;
            return;
        }
        if (haveMax && ts < maxTs - LATENESS_MS) {
            late++;
            return;
        }
        Rec rec = table.get(key);
        if (rec == null && table.size() >= maxKeys) {
            sweep();
            if (table.size() >= maxKeys) {
                refused++;
                return;
            }
        }
        applied++;
        apply(rec, key, ts, amount);
    }

    void apply(Rec rec, long key, long ts, long amount) {
        if (rec == null) {
            rec = new Rec();
            rec.lastTs = ts;
            table.put(key, rec);
        }
        long b = ts / BUCKET_MS;
        // (1) the bucket of the event
        int s = (int) (b % RING_LEN);
        if (rec.ringId[s] != b) {
            rec.ringId[s] = b;
            rec.ringCount[s] = 0;
            rec.ringSum[s] = 0;
        }
        rec.ringCount[s]++;
        rec.ringSum[s] = satAdd(rec.ringSum[s], amount);
        // (2) the window, this event included; the window sum is formed because saturation is counted
        long wcount = 0;
        long wsum = 0;
        for (long id = Math.max(b - N_BUCKETS + 1, 0); id <= b; id++) {
            int t = (int) (id % RING_LEN);
            if (rec.ringId[t] == id) {
                wcount += rec.ringCount[t];
                wsum = satAdd(wsum, rec.ringSum[t]);
            }
        }
        // (3) the two fixed rules, on the lifetime totals before this event
        long pcount = rec.count;
        long psum = rec.sum;
        long sinceA = rec.hasAlert ? ts - rec.lastAlert : NO_ALERT_SINCE;
        long lhs = satMul(amount, pcount);
        long rhs = satMul(OUT_FACTOR, psum);
        long score = 0;
        if (wcount >= VEL_N) {
            score += VEL_WEIGHT;
        }
        if (pcount >= OUT_MIN_EVENTS && amount >= OUT_MIN_AMOUNT && lhs > rhs) {
            score += OUT_WEIGHT;
        }
        if (score >= THRESHOLD && sinceA >= COOLDOWN_MS) {
            alerts++;
            rec.hasAlert = true;
            rec.lastAlert = ts;
            out.print("alert key=" + key + " ts=" + ts + " score=" + score + "\n");
        }
        // (4) the lifetime totals, and the key's last time
        rec.count++;
        rec.sum = satAdd(rec.sum, amount);
        rec.lastTs = Math.max(rec.lastTs, ts);
        if (!haveMax || ts > maxTs) {
            maxTs = ts;
        }
        haveMax = true;
    }

    public static void main(String[] args) throws IOException {
        if (args.length < 1) {
            System.err.println("usage: java -cp DIR Twin FILE [MAX_KEYS]");
            System.exit(2);
        }
        int maxKeys = 4096;
        if (args.length > 1) {
            long v = args[1].matches("[0-9]{1,7}") ? Long.parseLong(args[1]) : -1;
            if (v < 1 || v > 1_048_576) {
                System.err.println("bad MAX_KEYS (digits only, 1 to 1048576)");
                System.exit(2);
            }
            maxKeys = (int) v;
        }
        PrintStream out = new PrintStream(new BufferedOutputStream(System.out, 1 << 16), false, StandardCharsets.US_ASCII);
        Twin t = new Twin(maxKeys, out);
        byte[] buf = new byte[1 << 16];
        byte[] line = new byte[MAX_LINE + 2];
        int kept = 0;
        long lineLen = 0;
        long pos = 0;
        long resume = 0;
        InputStream in0 = null;
        try {
            in0 = new FileInputStream(args[0]);
        } catch (IOException e) {
            System.err.println("cannot open " + args[0] + ": " + e.getMessage());
            System.exit(2);
        }
        try (InputStream in = in0) {
            int n;
            while ((n = in.read(buf)) > 0) {
                for (int i = 0; i < n; i++) {
                    byte c = buf[i];
                    if (c == '\n') {
                        t.line(line, (int) Math.min(lineLen, MAX_LINE + 1));
                        kept = 0;
                        lineLen = 0;
                        resume = pos + i + 1;
                    } else {
                        lineLen++;
                        if (kept < line.length) {
                            line[kept++] = c;
                        }
                    }
                }
                pos += n;
            }
        }
        out.print("counters read=" + t.read + " applied=" + t.applied + " late=" + t.late + " future=" + t.future
                + " bad=" + t.bad + " refused=" + t.refused + " evicted=" + t.evicted + " sweeps=" + t.sweeps
                + " alerts=" + t.alerts + " saturated=" + t.saturated + "\n");
        out.print("resume " + resume + "\n");
        out.print("keys " + t.table.size() + "\n");
        out.flush();
    }
}
