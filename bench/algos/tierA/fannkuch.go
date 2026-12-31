// Tier A fannkuch, Go twin (fannkuch-redux from its public description). Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func main() {
	n := 10
	if len(os.Args) > 1 {
		n, _ = strconv.Atoi(os.Args[1])
	}
	perm1 := make([]int, n)
	perm := make([]int, n)
	count := make([]int, n)
	for i := range perm1 {
		perm1[i] = i
	}
	var maxflips, checksum, permCount int64
	r := n
	for {
		for r != 1 {
			count[r-1] = r
			r--
		}
		copy(perm, perm1)
		var f int64
		first := perm[0]
		for first != 0 {
			for lo, hi := 0, first; lo < hi; lo, hi = lo+1, hi-1 {
				perm[lo], perm[hi] = perm[hi], perm[lo]
			}
			f++
			first = perm[0]
		}
		if f > maxflips {
			maxflips = f
		}
		if permCount%2 == 0 {
			checksum += f
		} else {
			checksum -= f
		}
		for {
			if r == n {
				fmt.Printf("chk 1 %020d\n", checksum*100+maxflips)
				return
			}
			p0 := perm1[0]
			for j := 0; j < r; j++ {
				perm1[j] = perm1[j+1]
			}
			perm1[r] = p0
			count[r]--
			if count[r] > 0 {
				break
			}
			r++
		}
		permCount++
	}
}
