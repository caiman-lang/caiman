// Tier B heap, Go twin. Build: go build. Args: n
// Binary min-heap in one []int64 of n (0-based, children 2i+1 and 2i+2): n values pushed one by one, then n pops (same algorithm and data layout as the Caiman source).
package main

import (
	"fmt"
	"os"
	"strconv"
)

func siftUp(h []int64, start int) {
	i := start
	for i > 0 {
		p := (i - 1) / 2
		if h[p] > h[i] {
			h[p], h[i] = h[i], h[p]
			i = p
		} else {
			break
		}
	}
}

func siftDown(h []int64, size int) {
	i := 0
	for {
		c := 2*i + 1
		if c >= size {
			break
		}
		m := c
		if c+1 < size && h[c+1] < h[c] {
			m = c + 1
		}
		if h[m] < h[i] {
			h[i], h[m] = h[m], h[i]
			i = m
		} else {
			break
		}
	}
}

func main() {
	n := 500000
	if len(os.Args) > 1 {
		n, _ = strconv.Atoi(os.Args[1])
	}
	h := make([]int64, n)
	x := int64(12345)
	size := 0
	for i := 0; i < n; i++ {
		x = (x*1103515245 + 12345) % 2147483648
		h[size] = x % 1048576
		siftUp(h, size)
		size++
	}
	var chk int64
	for k := 0; k < n; k++ {
		top := h[0]
		size--
		h[0] = h[size]
		siftDown(h, size)
		chk += top * int64(k+1)
	}
	fmt.Printf("chk 1 %020d\n", chk)
}
