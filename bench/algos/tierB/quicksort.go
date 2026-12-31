// Tier B quicksort, Go twin (same Hoare scheme). Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func qsort(a []uint32, lo, hi int64) {
	if lo < hi {
		pivot := a[(lo+hi)/2]
		i, j := lo, hi
		for i <= j {
			for a[i] < pivot {
				i++
			}
			for a[j] > pivot {
				j--
			}
			if i <= j {
				a[i], a[j] = a[j], a[i]
				i++
				j--
			}
		}
		qsort(a, lo, j)
		qsort(a, i, hi)
	}
}

func main() {
	n := 200000
	if len(os.Args) > 1 {
		n, _ = strconv.Atoi(os.Args[1])
	}
	a := make([]uint32, n)
	x := int64(12345)
	for i := range a {
		x = (x*1103515245 + 12345) % 2147483648
		a[i] = uint32(x % 1048576)
	}
	qsort(a, 0, int64(n)-1)
	var chk int64
	for i, v := range a {
		chk += int64(v) * int64(i+1)
	}
	fmt.Printf("chk 1 %020d\n", chk)
}
