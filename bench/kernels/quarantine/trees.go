// K0 binary trees, Go twin (lane 065, notes only). Depth from argv (default 16). Leaf = nil.
package main

import (
	"fmt"
	"os"
	"strconv"
)

type Tree struct {
	l, r *Tree
	v    int64
}

func build(d int64) *Tree {
	if d == 0 {
		return nil
	}
	return &Tree{build(d - 1), build(d - 1), d}
}

func sum(t *Tree) int64 {
	if t == nil {
		return 0
	}
	return sum(t.l) + t.v + sum(t.r)
}

func main() {
	d := int64(16)
	if len(os.Args) > 1 {
		d, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	fmt.Printf("chk 1 %020d\n", sum(build(d)))
}
