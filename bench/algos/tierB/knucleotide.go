// Tier B knucleotide, Go twin (see knucleotide.cm for the definition). Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func countK(seq []byte, k int) int64 {
	size := 1 << (2 * uint(k))
	mask := size - 1
	counts := make([]int64, size)
	key := 0
	for i, c := range seq {
		key = ((key << 2) | int(c)) & mask
		if i+1 >= k {
			counts[key]++
		}
	}
	var s int64
	for _, c := range counts {
		s += c * c
	}
	return s
}

func main() {
	n := 2000000
	if len(os.Args) > 1 {
		n, _ = strconv.Atoi(os.Args[1])
	}
	seq := make([]byte, n)
	x := int64(42)
	for i := range seq {
		x = (x*3877 + 29573) % 139968
		seq[i] = byte(x * 4 / 139968)
	}
	var t int64
	for _, k := range []int{1, 2, 3, 4, 6, 8} {
		t += countK(seq, k)
	}
	fmt.Printf("chk 1 %020d\n", t)
}
