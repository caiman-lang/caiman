// Tier A tak, Go twin. Build: go build. Args: x y
package main

import (
	"fmt"
	"os"
	"strconv"
)

func tak(x, y, z int64) int64 {
	if y < x {
		return tak(tak(x-1, y, z), tak(y-1, z, x), tak(z-1, x, y))
	}
	return z
}

func main() {
	x, y := int64(18), int64(12)
	if len(os.Args) > 2 {
		x, _ = strconv.ParseInt(os.Args[1], 10, 64)
		y, _ = strconv.ParseInt(os.Args[2], 10, 64)
	}
	var s int64
	for z := int64(2); z < 6; z++ {
		s += tak(x, y, z)
	}
	fmt.Printf("chk 1 %020d\n", s)
}
