package main

import (
	"bufio"
	"bytes"
	"container/heap"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"time"
)

// ---------- W1: 1BRC-shaped weather ----------

type w1Agg struct {
	min   int64
	max   int64
	sum   int64
	count int64
}

func parseTenths(b []byte) (int64, bool) {
	if len(b) == 0 {
		return 0, false
	}
	neg := false
	i := 0
	if b[0] == '-' {
		neg = true
		i = 1
	}
	var whole int64
	sawDigit := false
	for i < len(b) && b[i] != '.' {
		c := b[i]
		if c < '0' || c > '9' {
			return 0, false
		}
		whole = whole*10 + int64(c-'0')
		sawDigit = true
		i++
	}
	if !sawDigit || i+2 != len(b) || b[i] != '.' || b[i+1] < '0' || b[i+1] > '9' {
		return 0, false
	}
	val := whole*10 + int64(b[i+1]-'0')
	if neg {
		val = -val
	}
	return val, true
}

func fmtTenths(v int64) string {
	if v == 0 {
		return "0.0"
	}
	if v < 0 {
		a := -v
		return fmt.Sprintf("-%d.%d", a/10, a%10)
	}
	return fmt.Sprintf("%d.%d", v/10, v%10)
}

func meanTenthsExact(sum, count int64) int64 {
	if sum >= 0 {
		return (sum*2 + count) / (2 * count)
	}
	return -(((-sum)*2 + count) / (2 * count))
}

func runW1(inputPath, outPath string) error {
	f, err := os.Open(inputPath)
	if err != nil {
		return err
	}
	defer f.Close()

	reader := bufio.NewReaderSize(f, 1<<20)
	agg := make(map[string]*w1Agg, 1024)
	var rows uint64

	for {
		line, err := reader.ReadBytes('\n')
		if len(line) > 0 {
			if line[len(line)-1] == '\n' {
				line = line[:len(line)-1]
			}
			if len(line) > 0 {
				if idx := bytes.IndexByte(line, ';'); idx >= 0 {
					if t, ok := parseTenths(line[idx+1:]); ok {
						rows++
						key := string(line[:idx])
						st, exists := agg[key]
						if !exists {
							agg[key] = &w1Agg{min: t, max: t, sum: t, count: 1}
						} else {
							if t < st.min {
								st.min = t
							}
							if t > st.max {
								st.max = t
							}
							st.sum += t
							st.count++
						}
					}
				}
			}
		}
		if err == io.EOF {
			break
		}
		if err != nil {
			return err
		}
	}

	keys := make([]string, 0, len(agg))
	for k := range agg {
		keys = append(keys, k)
	}
	sort.Strings(keys)

	h := sha256.New()
	var w *bufio.Writer
	if outPath != "" {
		of, err := os.Create(outPath)
		if err != nil {
			return err
		}
		defer of.Close()
		w = bufio.NewWriterSize(of, 1<<20)
	}

	for _, k := range keys {
		st := agg[k]
		row := fmt.Sprintf("%s=%s/%s/%s\n", k, fmtTenths(st.min), fmtTenths(meanTenthsExact(st.sum, st.count)), fmtTenths(st.max))
		h.Write([]byte(row))
		if w != nil {
			if _, err := w.WriteString(row); err != nil {
				return err
			}
		}
	}
	if w != nil {
		if err := w.Flush(); err != nil {
			return err
		}
	}
	fmt.Printf("{\"workload\":\"w1\",\"rows\":%d,\"stations\":%d,\"sha256\":\"%s\"}\n",
		rows, len(keys), hex.EncodeToString(h.Sum(nil)))
	return nil
}

// ---------- W2: skewed & dirty NYC-Taxi CSV + NDJSON ----------

type w2Agg struct {
	count   int64
	sumFare int64
	sumTip  int64
	minFare int64
	maxFare int64
}

func parseInt64Strict(s string) (int64, bool) {
	if len(s) == 0 {
		return 0, false
	}
	v, err := strconv.ParseInt(s, 10, 64)
	if err != nil {
		return 0, false
	}
	return v, true
}

func parseW2CSV(line string) (int64, int64, int64, bool) {
	parts := strings.Split(line, ",")
	if len(parts) != 5 {
		return 0, 0, 0, false
	}
	v, ok1 := parseInt64Strict(parts[0])
	z, ok2 := parseInt64Strict(parts[1])
	f, ok3 := parseInt64Strict(parts[2])
	t, ok4 := parseInt64Strict(parts[3])
	d, ok5 := parseInt64Strict(parts[4])
	if !ok1 || !ok2 || !ok3 || !ok4 || !ok5 {
		return 0, 0, 0, false
	}
	if v >= 1 && v <= 4 && z >= 1 && z <= 256 && f >= 0 && t >= 0 && d >= 0 {
		return z, f, t, true
	}
	return 0, 0, 0, false
}

func parseW2NDJSON(line string) (int64, int64, int64, bool) {
	dec := json.NewDecoder(strings.NewReader(line))
	dec.UseNumber()
	var m map[string]any
	if err := dec.Decode(&m); err != nil {
		return 0, 0, 0, false
	}
	// Ensure no trailing junk
	if dec.More() {
		return 0, 0, 0, false
	}
	getInt := func(key string) (int64, bool) {
		raw, ok := m[key]
		if !ok {
			return 0, false
		}
		num, ok := raw.(json.Number)
		if !ok {
			return 0, false
		}
		return parseInt64Strict(num.String())
	}
	v, ok1 := getInt("vendor_id")
	z, ok2 := getInt("zone_id")
	f, ok3 := getInt("fare_cents")
	t, ok4 := getInt("tip_cents")
	d, ok5 := getInt("distance_m")
	if !ok1 || !ok2 || !ok3 || !ok4 || !ok5 {
		return 0, 0, 0, false
	}
	if v >= 1 && v <= 4 && z >= 1 && z <= 256 && f >= 0 && t >= 0 && d >= 0 {
		return z, f, t, true
	}
	return 0, 0, 0, false
}

func processW2File(path string, hasHeader, isJSON bool, aggOut, dlqOut string) (uint64, uint64, string, string, error) {
	f, err := os.Open(path)
	if err != nil {
		return 0, 0, "", "", err
	}
	defer f.Close()

	reader := bufio.NewReaderSize(f, 1<<20)
	agg := make(map[int64]*w2Agg, 512)
	hDLQ := sha256.New()
	var wDLQ *bufio.Writer
	if dlqOut != "" {
		df, err := os.Create(dlqOut)
		if err != nil {
			return 0, 0, "", "", err
		}
		defer df.Close()
		wDLQ = bufio.NewWriterSize(df, 1<<20)
	}

	var lno uint64
	var validRows uint64
	var dlqCount uint64

	for {
		lineBytes, err := reader.ReadBytes('\n')
		if len(lineBytes) > 0 {
			lno++
			if lineBytes[len(lineBytes)-1] == '\n' {
				lineBytes = lineBytes[:len(lineBytes)-1]
			}
			line := string(lineBytes)
			if !(hasHeader && lno == 1) {
				var z, fare, tip int64
				var ok bool
				if isJSON {
					z, fare, tip, ok = parseW2NDJSON(line)
				} else {
					z, fare, tip, ok = parseW2CSV(line)
				}
				if ok {
					validRows++
					st, exists := agg[z]
					if !exists {
						agg[z] = &w2Agg{count: 1, sumFare: fare, sumTip: tip, minFare: fare, maxFare: fare}
					} else {
						st.count++
						st.sumFare += fare
						st.sumTip += tip
						if fare < st.minFare {
							st.minFare = fare
						}
						if fare > st.maxFare {
							st.maxFare = fare
						}
					}
				} else {
					dlqCount++
					dlqLine := fmt.Sprintf("%d|%s\n", lno, line)
					hDLQ.Write([]byte(dlqLine))
					if wDLQ != nil {
						if _, err := wDLQ.WriteString(dlqLine); err != nil {
							return 0, 0, "", "", err
						}
					}
				}
			}
		}
		if err == io.EOF {
			break
		}
		if err != nil {
			return 0, 0, "", "", err
		}
	}
	if wDLQ != nil {
		if err := wDLQ.Flush(); err != nil {
			return 0, 0, "", "", err
		}
	}

	zones := make([]int64, 0, len(agg))
	for z := range agg {
		zones = append(zones, z)
	}
	sort.Slice(zones, func(i, j int) bool { return zones[i] < zones[j] })

	hAgg := sha256.New()
	var wAgg *bufio.Writer
	if aggOut != "" {
		af, err := os.Create(aggOut)
		if err != nil {
			return 0, 0, "", "", err
		}
		defer af.Close()
		wAgg = bufio.NewWriterSize(af, 1<<20)
	}
	for _, z := range zones {
		st := agg[z]
		row := fmt.Sprintf("%d,%d,%d,%d,%d,%d\n", z, st.count, st.sumFare, st.sumTip, st.minFare, st.maxFare)
		hAgg.Write([]byte(row))
		if wAgg != nil {
			if _, err := wAgg.WriteString(row); err != nil {
				return 0, 0, "", "", err
			}
		}
	}
	if wAgg != nil {
		if err := wAgg.Flush(); err != nil {
			return 0, 0, "", "", err
		}
	}

	return validRows, dlqCount, hex.EncodeToString(hAgg.Sum(nil)), hex.EncodeToString(hDLQ.Sum(nil)), nil
}

func runW2(csvPath, ndjsonPath, outDir string) error {
	var csvAgg, csvDLQ, jsonAgg, jsonDLQ string
	if outDir != "" {
		if err := os.MkdirAll(outDir, 0o755); err != nil {
			return err
		}
		csvAgg = filepath.Join(outDir, "w2_csv_agg.out")
		csvDLQ = filepath.Join(outDir, "w2_csv_dlq.out")
		jsonAgg = filepath.Join(outDir, "w2_ndjson_agg.out")
		jsonDLQ = filepath.Join(outDir, "w2_ndjson_dlq.out")
	}
	cv, cd, cAggH, cDLQH, err := processW2File(csvPath, true, false, csvAgg, csvDLQ)
	if err != nil {
		return err
	}
	jv, jd, jAggH, jDLQH, err := processW2File(ndjsonPath, false, true, jsonAgg, jsonDLQ)
	if err != nil {
		return err
	}
	fmt.Printf("{\"workload\":\"w2\",\"csv_valid\":%d,\"csv_dlq\":%d,\"csv_agg_sha256\":\"%s\",\"csv_dlq_sha256\":\"%s\",\"ndjson_valid\":%d,\"ndjson_dlq\":%d,\"ndjson_agg_sha256\":\"%s\",\"ndjson_dlq_sha256\":\"%s\"}\n",
		cv, cd, cAggH, cDLQH, jv, jd, jAggH, jDLQH)
	return nil
}

// ---------- W3: Out-of-core hash-partitioned join & rollup ----------

type w3OrderState struct {
	status byte
	count  int64
	sum    int64
	min    int64
	max    int64
}

type w3Row struct {
	orderkey int64
	partIdx  int
	status   byte
	count    int64
	sum      int64
	min      int64
	max      int64
}

type rowMinHeap []w3Row

func (h rowMinHeap) Len() int           { return len(h) }
func (h rowMinHeap) Less(i, j int) bool { return h[i].orderkey < h[j].orderkey }
func (h rowMinHeap) Swap(i, j int)      { h[i], h[j] = h[j], h[i] }
func (h *rowMinHeap) Push(x any)        { *h = append(*h, x.(w3Row)) }
func (h *rowMinHeap) Pop() any {
	old := *h
	n := len(old)
	item := old[n-1]
	*h = old[:n-1]
	return item
}

func readPartRecord(r *bufio.Reader, partIdx int) (w3Row, bool, error) {
	var buf [41]byte
	_, err := io.ReadFull(r, buf[:])
	if err == io.EOF {
		return w3Row{}, false, nil
	}
	if err != nil {
		return w3Row{}, false, err
	}
	return w3Row{
		orderkey: int64(binary.BigEndian.Uint64(buf[0:8])),
		partIdx:  partIdx,
		status:   buf[8],
		count:    int64(binary.BigEndian.Uint64(buf[9:17])),
		sum:      int64(binary.BigEndian.Uint64(buf[17:25])),
		min:      int64(binary.BigEndian.Uint64(buf[25:33])),
		max:      int64(binary.BigEndian.Uint64(buf[33:41])),
	}, true, nil
}

func runW3(ordersPath, lineitemPath, outPath, spillDir string, partitions int) error {
	if err := os.MkdirAll(spillDir, 0o755); err != nil {
		return err
	}
	if partitions < 1 {
		partitions = 64
	}

	// Phase 1: partition orders
	{
		files := make([]*os.File, partitions)
		writers := make([]*bufio.Writer, partitions)
		for p := 0; p < partitions; p++ {
			f, err := os.Create(filepath.Join(spillDir, fmt.Sprintf("ord_%d.bin", p)))
			if err != nil {
				return err
			}
			files[p] = f
			writers[p] = bufio.NewWriterSize(f, 32*1024)
		}
		fo, err := os.Open(ordersPath)
		if err != nil {
			return err
		}
		r := bufio.NewReaderSize(fo, 1<<20)
		first := true
		var rec [9]byte
		for {
			line, err := r.ReadBytes('\n')
			if len(line) > 0 {
				if first {
					first = false
				} else {
					if line[len(line)-1] == '\n' {
						line = line[:len(line)-1]
					}
					parts := strings.SplitN(string(line), ",", 4)
					if len(parts) >= 3 {
						if k, ok := parseInt64Strict(parts[0]); ok && len(parts[2]) > 0 {
							part := int((uint64(k) * 0x9E3779B97F4A7C15) % uint64(partitions))
							binary.BigEndian.PutUint64(rec[0:8], uint64(k))
							rec[8] = parts[2][0]
							if _, err := writers[part].Write(rec[:]); err != nil {
								fo.Close()
								return err
							}
						}
					}
				}
			}
			if err == io.EOF {
				break
			}
			if err != nil {
				fo.Close()
				return err
			}
		}
		fo.Close()
		for p := 0; p < partitions; p++ {
			if err := writers[p].Flush(); err != nil {
				return err
			}
			files[p].Close()
		}
	}

	// Phase 2: partition lineitem
	{
		files := make([]*os.File, partitions)
		writers := make([]*bufio.Writer, partitions)
		for p := 0; p < partitions; p++ {
			f, err := os.Create(filepath.Join(spillDir, fmt.Sprintf("li_%d.bin", p)))
			if err != nil {
				return err
			}
			files[p] = f
			writers[p] = bufio.NewWriterSize(f, 32*1024)
		}
		fl, err := os.Open(lineitemPath)
		if err != nil {
			return err
		}
		r := bufio.NewReaderSize(fl, 1<<20)
		first := true
		var rec [16]byte
		for {
			line, err := r.ReadBytes('\n')
			if len(line) > 0 {
				if first {
					first = false
				} else {
					if line[len(line)-1] == '\n' {
						line = line[:len(line)-1]
					}
					parts := strings.SplitN(string(line), ",", 7)
					if len(parts) >= 6 {
						k, ok1 := parseInt64Strict(parts[0])
						price, ok2 := parseInt64Strict(parts[5])
						if ok1 && ok2 {
							part := int((uint64(k) * 0x9E3779B97F4A7C15) % uint64(partitions))
							binary.BigEndian.PutUint64(rec[0:8], uint64(k))
							binary.BigEndian.PutUint64(rec[8:16], uint64(price))
							if _, err := writers[part].Write(rec[:]); err != nil {
								fl.Close()
								return err
							}
						}
					}
				}
			}
			if err == io.EOF {
				break
			}
			if err != nil {
				fl.Close()
				return err
			}
		}
		fl.Close()
		for p := 0; p < partitions; p++ {
			if err := writers[p].Flush(); err != nil {
				return err
			}
			files[p].Close()
		}
	}

	// Phase 3: per-partition join + aggregate + sorted spill run
	var spillBytes int64
	for p := 0; p < partitions; p++ {
		ordP := filepath.Join(spillDir, fmt.Sprintf("ord_%d.bin", p))
		liP := filepath.Join(spillDir, fmt.Sprintf("li_%d.bin", p))
		if st, err := os.Stat(ordP); err == nil {
			spillBytes += st.Size()
		}
		if st, err := os.Stat(liP); err == nil {
			spillBytes += st.Size()
		}

		m := make(map[int64]*w3OrderState)
		{
			f, err := os.Open(ordP)
			if err != nil {
				return err
			}
			r := bufio.NewReaderSize(f, 64*1024)
			var buf [9]byte
			for {
				_, err := io.ReadFull(r, buf[:])
				if err == io.EOF {
					break
				}
				if err != nil {
					f.Close()
					return err
				}
				k := int64(binary.BigEndian.Uint64(buf[0:8]))
				m[k] = &w3OrderState{status: buf[8], min: 1<<62 - 1, max: -(1 << 62)}
			}
			f.Close()
		}
		{
			f, err := os.Open(liP)
			if err != nil {
				return err
			}
			r := bufio.NewReaderSize(f, 64*1024)
			var buf [16]byte
			for {
				_, err := io.ReadFull(r, buf[:])
				if err == io.EOF {
					break
				}
				if err != nil {
					f.Close()
					return err
				}
				k := int64(binary.BigEndian.Uint64(buf[0:8]))
				price := int64(binary.BigEndian.Uint64(buf[8:16]))
				if st, ok := m[k]; ok {
					st.count++
					st.sum += price
					if price < st.min {
						st.min = price
					}
					if price > st.max {
						st.max = price
					}
				}
			}
			f.Close()
		}
		_ = os.Remove(ordP)
		_ = os.Remove(liP)

		rows := make([]w3Row, 0, len(m))
		for k, st := range m {
			if st.count > 0 {
				rows = append(rows, w3Row{
					orderkey: k,
					status:   st.status,
					count:    st.count,
					sum:      st.sum,
					min:      st.min,
					max:      st.max,
				})
			}
		}
		sort.Slice(rows, func(i, j int) bool { return rows[i].orderkey < rows[j].orderkey })

		runP := filepath.Join(spillDir, fmt.Sprintf("run_%d.bin", p))
		rf, err := os.Create(runP)
		if err != nil {
			return err
		}
		rw := bufio.NewWriterSize(rf, 64*1024)
		var outBuf [41]byte
		for _, row := range rows {
			binary.BigEndian.PutUint64(outBuf[0:8], uint64(row.orderkey))
			outBuf[8] = row.status
			binary.BigEndian.PutUint64(outBuf[9:17], uint64(row.count))
			binary.BigEndian.PutUint64(outBuf[17:25], uint64(row.sum))
			binary.BigEndian.PutUint64(outBuf[25:33], uint64(row.min))
			binary.BigEndian.PutUint64(outBuf[33:41], uint64(row.max))
			if _, err := rw.Write(outBuf[:]); err != nil {
				rf.Close()
				return err
			}
		}
		if err := rw.Flush(); err != nil {
			rf.Close()
			return err
		}
		rf.Close()
	}

	// Phase 4: k-way merge
	runFiles := make([]*os.File, partitions)
	readers := make([]*bufio.Reader, partitions)
	pq := &rowMinHeap{}
	heap.Init(pq)
	for p := 0; p < partitions; p++ {
		f, err := os.Open(filepath.Join(spillDir, fmt.Sprintf("run_%d.bin", p)))
		if err != nil {
			return err
		}
		runFiles[p] = f
		readers[p] = bufio.NewReaderSize(f, 8*1024)
		if row, ok, err := readPartRecord(readers[p], p); err != nil {
			return err
		} else if ok {
			heap.Push(pq, row)
		}
	}

	h := sha256.New()
	var w *bufio.Writer
	if outPath != "" {
		of, err := os.Create(outPath)
		if err != nil {
			return err
		}
		defer of.Close()
		w = bufio.NewWriterSize(of, 1<<20)
	}

	var groups uint64
	for pq.Len() > 0 {
		item := heap.Pop(pq).(w3Row)
		groups++
		line := fmt.Sprintf("%d,%c,%d,%d,%d,%d\n", item.orderkey, item.status, item.count, item.sum, item.min, item.max)
		h.Write([]byte(line))
		if w != nil {
			if _, err := w.WriteString(line); err != nil {
				return err
			}
		}
		if nextRow, ok, err := readPartRecord(readers[item.partIdx], item.partIdx); err != nil {
			return err
		} else if ok {
			heap.Push(pq, nextRow)
		}
	}
	if w != nil {
		if err := w.Flush(); err != nil {
			return err
		}
	}
	for p := 0; p < partitions; p++ {
		runFiles[p].Close()
		_ = os.Remove(filepath.Join(spillDir, fmt.Sprintf("run_%d.bin", p)))
	}

	fmt.Printf("{\"workload\":\"w3\",\"groups\":%d,\"spill_bytes\":%d,\"partitions\":%d,\"sha256\":\"%s\"}\n",
		groups, spillBytes, partitions, hex.EncodeToString(h.Sum(nil)))
	return nil
}

func main() {
	workload := flag.String("workload", "w1", "w1|w2|w3")
	input := flag.String("input", "", "W1 input file")
	csvPath := flag.String("csv", "", "W2 CSV file")
	ndjsonPath := flag.String("ndjson", "", "W2 NDJSON file")
	ordersPath := flag.String("orders", "", "W3 orders CSV")
	lineitemPath := flag.String("lineitem", "", "W3 lineitem CSV")
	outPath := flag.String("out", "", "Output file path")
	outDir := flag.String("out-dir", "", "Output directory for W2")
	spillDir := flag.String("spill-dir", "scratch/go_spill", "Spill directory for W3")
	partitions := flag.Int("partitions", 64, "Hash partitions for W3")
	flag.Parse()

	t0 := time.Now()
	var err error
	switch *workload {
	case "w1":
		err = runW1(*input, *outPath)
	case "w2":
		err = runW2(*csvPath, *ndjsonPath, *outDir)
	case "w3":
		err = runW3(*ordersPath, *lineitemPath, *outPath, *spillDir, *partitions)
	default:
		fmt.Fprintf(os.Stderr, "unsupported workload: %s\n", *workload)
		os.Exit(2)
	}
	if err != nil {
		fmt.Fprintf(os.Stderr, "error: %v\n", err)
		os.Exit(1)
	}
	fmt.Fprintf(os.Stderr, "elapsed_ms=%.3f\n", float64(time.Since(t0).Microseconds())/1000.0)
}
