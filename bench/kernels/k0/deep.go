// K0 deep, Go twin (goroutine stacks grow on the heap, up to 1 GB by default). Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

//go:noinline
func sum(n int64) int64 {
	if n == 0 {
		return 0
	}
	return n + sum(n-1)
}

func main() {
	n := int64(1000000)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	fmt.Printf("chk 1 %020d\n", sum(n))
}
