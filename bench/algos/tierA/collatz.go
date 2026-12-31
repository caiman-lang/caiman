// Tier A collatz, Go twin. Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func main() {
	n := int64(300000)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	var best, bs int64
	for i := int64(1); i < n; i++ {
		x, steps := i, int64(0)
		for x != 1 {
			if x%2 == 0 {
				x = x / 2
			} else {
				x = 3*x + 1
			}
			steps++
		}
		if steps > best {
			best, bs = steps, i
		}
	}
	fmt.Printf("chk 1 %020d\n", best*10000000+bs)
}
