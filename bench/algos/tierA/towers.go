// Tier A towers, Go twin. Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func moveDisks(n, from, to, via int64) int64 {
	if n == 0 {
		return 0
	}
	return moveDisks(n-1, from, via, to) + (from*3 + to) + moveDisks(n-1, via, to, from)
}

func main() {
	n := int64(25)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	fmt.Printf("chk 1 %020d\n", moveDisks(n, 0, 1, 2))
}
