// Tier D ping-pong, Go twin (two goroutines, channels of capacity 1). Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func main() {
	n := int64(1000000)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	a := make(chan int64, 1)
	b := make(chan int64, 1)
	go func() {
		for i := int64(0); i < n; i++ {
			v := <-a
			b <- v + 1
		}
	}()
	var sum int64
	for i := int64(0); i < n; i++ {
		a <- i
		sum += <-b
	}
	fmt.Printf("chk 1 %020d\n", sum)
}
