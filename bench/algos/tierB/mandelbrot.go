// Tier B mandelbrot, Go twin. Build: go build. Args: n
package main

import (
	"fmt"
	"os"
	"strconv"
)

func inside(cr, ci float64) bool {
	zr, zi := 0.0, 0.0
	for i := 0; i < 50; i++ {
		t := zr*zr - zi*zi + cr
		zi = 2.0*zr*zi + ci
		zr = t
		if zr*zr+zi*zi > 4.0 {
			return false
		}
	}
	return true
}

func main() {
	n := int64(800)
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	var count int64
	for y := int64(0); y < n; y++ {
		for x := int64(0); x < n; x++ {
			if inside(2.0*float64(x)/float64(n)-1.5, 2.0*float64(y)/float64(n)-1.0) {
				count++
			}
		}
	}
	fmt.Printf("chk 1 %020d\n", count)
}
