// Tier B bintrees, Go twin (pointer nodes, garbage collected). Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

type Tree struct{ l, r *Tree }

func make_(d int64) *Tree {
	if d == 0 {
		return &Tree{}
	}
	return &Tree{make_(d - 1), make_(d - 1)}
}

func check(t *Tree) int64 {
	if t.l == nil {
		return 1
	}
	return 1 + check(t.l) + check(t.r)
}

func main() {
	n := int64(14)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	var total int64
	for d := int64(4); d <= n; d += 2 {
		for k := int64(0); k < 1<<uint(n-d+4); k++ {
			total += check(make_(d))
		}
	}
	fmt.Printf("chk 1 %020d\n", total)
}
