// Tier D fanin, Go twin (k goroutines, one unbuffered channel). Build: go build. Args: k n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func main() {
	k, n := int64(1), int64(250000)
	if len(os.Args) > 1 {
		k, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	if len(os.Args) > 2 {
		n, _ = strconv.ParseInt(os.Args[2], 10, 64)
	}
	c := make(chan int64)
	for j := int64(0); j < k; j++ {
		go func(j int64) {
			for m := int64(1); m <= n; m++ {
				c <- j*n + m
			}
		}(j)
	}
	var sum int64
	for t := int64(0); t < k*n; t++ {
		sum += <-c
	}
	fmt.Printf("chk 1 %020d\n", sum)
}
