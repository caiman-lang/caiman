// Tier B mergesort, Go twin. Build: go build. Args: n
// Top-down on half-open ranges, one auxiliary []int64 allocated once (same algorithm and data layout as the Caiman source).
package main

import (
	"fmt"
	"os"
	"strconv"
)

func msort(a, t []int64, lo, hi int) {
	if hi-lo >= 2 {
		mid := (lo + hi) / 2
		msort(a, t, lo, mid)
		msort(a, t, mid, hi)
		i, j, k := lo, mid, lo
		for k < hi {
			takeLeft := i < mid && (j >= hi || a[i] <= a[j])
			if takeLeft {
				t[k] = a[i]
				i++
			} else {
				t[k] = a[j]
				j++
			}
			k++
		}
		for c := lo; c < hi; c++ {
			a[c] = t[c]
		}
	}
}

func main() {
	n := 500000
	if len(os.Args) > 1 {
		n, _ = strconv.Atoi(os.Args[1])
	}
	a := make([]int64, n)
	t := make([]int64, n)
	x := int64(12345)
	for i := range a {
		x = (x*1103515245 + 12345) % 2147483648
		a[i] = x % 1048576
	}
	msort(a, t, 0, n)
	var chk int64
	for i, v := range a {
		chk += v * int64(i+1)
	}
	fmt.Printf("chk 1 %020d\n", chk)
}
