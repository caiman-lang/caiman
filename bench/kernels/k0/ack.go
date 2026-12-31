// K0 ack, Go twin. Args: n (ack(3, n))
package main

import (
	"fmt"
	"os"
	"strconv"
)

func ack(m, n int64) int64 {
	if m == 0 {
		return n + 1
	}
	if n == 0 {
		return ack(m-1, 1)
	}
	return ack(m-1, ack(m, n-1))
}

func main() {
	n := int64(9)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	fmt.Printf("chk 1 %020d\n", ack(3, n))
}
