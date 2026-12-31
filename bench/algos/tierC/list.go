// Tier C list, Go twin. Build: go build. Args: r
package main

import (
	"fmt"
	"os"
	"strconv"
)

type Element struct {
	val  int64
	next *Element
}

func makeList(n int64) *Element {
	if n == 0 {
		return nil
	}
	return &Element{val: n, next: makeList(n - 1)}
}

func next(l *Element) *Element {
	if l == nil {
		return nil
	}
	return l.next
}

func isShorterThan(x, y *Element) bool {
	if y == nil {
		return false
	}
	if x == nil {
		return true
	}
	return isShorterThan(x.next, y.next)
}

func tail(x, y, z *Element) *Element {
	if isShorterThan(y, x) {
		return tail(tail(next(x), y, z), tail(next(y), z, x), tail(next(z), x, y))
	}
	return z
}

func length(l *Element) int64 {
	if l == nil {
		return 0
	}
	return 1 + length(l.next)
}

func main() {
	r := int64(1000)
	if len(os.Args) > 1 {
		r, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	var total int64
	for i := int64(0); i < r; i++ {
		total += length(tail(makeList(15), makeList(10), makeList(6)))
	}
	fmt.Printf("chk 1 %020d\n", total)
}
