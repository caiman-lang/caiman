// Tier A sieve, Go twin. Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func main() {
	n := 5000000
	if len(os.Args) > 1 {
		n, _ = strconv.Atoi(os.Args[1])
	}
	f := make([]byte, n)
	count := int64(0)
	for i := 2; i < n; i++ {
		if f[i] == 0 {
			count++
			for j := i * i; j < n; j += i {
				f[j] = 1
			}
		}
	}
	fmt.Printf("chk 1 %020d\n", count)
}
