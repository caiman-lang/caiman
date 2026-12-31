// Tier A permute, Go twin. Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func permute(a []byte, k int) int64 {
	n := len(a)
	if k == n-1 {
		return int64(a[0])*31 + int64(a[n-1])
	}
	var sum int64
	for i := k; i < n; i++ {
		a[k], a[i] = a[i], a[k]
		sum += permute(a, k+1)
		a[k], a[i] = a[i], a[k]
	}
	return sum
}

func main() {
	n := 10
	if len(os.Args) > 1 {
		n, _ = strconv.Atoi(os.Args[1])
	}
	a := make([]byte, n)
	for i := range a {
		a[i] = byte(i + 1)
	}
	fmt.Printf("chk 1 %020d\n", permute(a, 0))
}
