// K0 tak, Go twin (lane 065). Args: x y z (default 18 12 6)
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

func arg(i int, d int64) int64 {
	if len(os.Args) > i+1 {
		v, _ := strconv.ParseInt(os.Args[i+1], 10, 64)
		return v
	}
	return d
}

func main() {
	fmt.Printf("chk 1 %020d\n", tak(arg(0, 18), arg(1, 12), arg(2, 6)))
}
