// Tier D thread-ring, Go twin (503 goroutines, channels of capacity 1). Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

const R = 503

func main() {
	n := int64(1000000)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	chans := make([]chan int64, R)
	for i := range chans {
		chans[i] = make(chan int64, 1)
	}
	result := make(chan int64, 1)
	for i := 0; i < R; i++ {
		go func(id int, in, out chan int64) {
			for {
				t := <-in
				if t == 0 {
					result <- int64(id)
					return
				}
				out <- t - 1
			}
		}(i+1, chans[i], chans[(i+1)%R])
	}
	chans[0] <- n
	fmt.Printf("chk 1 %020d\n", <-result)
}
