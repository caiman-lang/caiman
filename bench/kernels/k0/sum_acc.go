// K0 sum_acc, Go twin (lane 065). Args: n (default 10000000)
package main

import (
	"fmt"
	"os"
	"strconv"
)

func sumAcc(n, acc int64) int64 {
	if n == 0 {
		return acc
	}
	return sumAcc(n-1, acc+n)
}

func main() {
	n := int64(10000000)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	fmt.Printf("chk 1 %020d\n", sumAcc(n, 0))
}
