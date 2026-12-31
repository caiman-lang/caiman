// Tier A nqueens, Go twin. Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func place(all, cols, d1, d2 int64) int64 {
	if cols == all {
		return 1
	}
	avail := all & ^(cols | d1 | d2)
	var count int64
	for avail != 0 {
		bit := avail & (0 - avail)
		avail ^= bit
		count += place(all, cols|bit, ((d1|bit)<<1)&all, (d2|bit)>>1)
	}
	return count
}

func main() {
	n := int64(13)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	fmt.Printf("chk 1 %020d\n", place((1<<n)-1, 0, 0, 0))
}
