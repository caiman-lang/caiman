// Tier B matmul, Go twin. Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func main() {
	n := 120
	if len(os.Args) > 1 {
		n, _ = strconv.Atoi(os.Args[1])
	}
	a := make([]int64, n*n)
	b := make([]int64, n*n)
	c := make([]int64, n*n)
	for i := 0; i < n; i++ {
		for j := 0; j < n; j++ {
			a[i*n+j] = int64((i*7 + j*3) % 11)
			b[i*n+j] = int64((i*5 + j*2) % 13)
		}
	}
	for i := 0; i < n; i++ {
		for j := 0; j < n; j++ {
			var s int64
			for k := 0; k < n; k++ {
				s += a[i*n+k] * b[k*n+j]
			}
			c[i*n+j] = s
		}
	}
	var chk int64
	for i := 0; i < n; i++ {
		for j := 0; j < n; j++ {
			chk += c[i*n+j] * int64(i+j+1)
		}
	}
	fmt.Printf("chk 1 %020d\n", chk)
}
