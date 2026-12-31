// Tier C dispatch, Go twin with three variants chosen by the second argument: 0 switch, 1 interface method, 2 function values.
// Build: go build. Args: n [mode]
package main

import (
	"fmt"
	"os"
	"strconv"
)

type Apply interface{ Go(x int64) int64 }
type A1 struct{}
type M3 struct{}
type X5 struct{}
type H struct{}

func (A1) Go(x int64) int64 { return x + 1 }
func (M3) Go(x int64) int64 { return (x * 3) % 1000003 }
func (X5) Go(x int64) int64 { return x ^ 5 }
func (H) Go(x int64) int64  { return x/2 + 7 }

func apply(k int64, x int64) int64 {
	switch k {
	case 0:
		return x + 1
	case 1:
		return (x * 3) % 1000003
	case 2:
		return x ^ 5
	}
	return x/2 + 7
}

func main() {
	n, mode := int64(10000000), 0
	if len(os.Args) > 1 {
		n, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	if len(os.Args) > 2 {
		mode, _ = strconv.Atoi(os.Args[2])
	}
	objs := []Apply{A1{}, M3{}, X5{}, H{}}
	fns := []func(int64) int64{
		func(x int64) int64 { return x + 1 },
		func(x int64) int64 { return (x * 3) % 1000003 },
		func(x int64) int64 { return x ^ 5 },
		func(x int64) int64 { return x/2 + 7 },
	}
	x := int64(1)
	for i := int64(0); i < n; i++ {
		k := i % 4
		switch mode {
		case 0:
			x = apply(k, x)
		case 1:
			x = objs[k].Go(x)
		default:
			x = fns[k](x)
		}
	}
	fmt.Printf("chk 1 %020d\n", x)
}
