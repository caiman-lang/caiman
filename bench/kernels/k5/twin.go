// K5 dispatch, Go twin of kernel_match.cm: an interface slice variant, a map[int]func variant, and a registry variant
// (a dense array of three func values indexed by the key, lane 035 S6). Same arithmetic and
// checksum line as the Caiman and Rust kernels. Build: go build -o k5_twin twin.go.
// Args: <sorted|shuffled> <N> <iface|map|registry>. Output: "chk 1 <20 digits>".
package main

import (
	"fmt"
	"os"
	"strconv"
)

type op interface {
	apply(x, acc int) int
}

type opA struct{}
type opB struct{}
type opC struct{}

func (opA) apply(x, acc int) int { return acc + 1 }
func (opB) apply(x, acc int) int { return acc + 2*x }
func (opC) apply(x, acc int) int { return acc + 3*x }

func main() {
	if len(os.Args) != 4 {
		fmt.Fprintln(os.Stderr, "usage: k5_twin <sorted|shuffled> <N> <iface|map|registry>")
		os.Exit(2)
	}
	shuffled := os.Args[1] == "shuffled"
	if os.Args[1] != "shuffled" && os.Args[1] != "sorted" {
		fmt.Fprintln(os.Stderr, "order must be sorted or shuffled")
		os.Exit(2)
	}
	n, err := strconv.Atoi(os.Args[2])
	if err != nil {
		panic(err)
	}
	block := (n + 2) / 3
	selector := func(i int) int {
		if shuffled {
			p := i*2654435761 + 7
			q := p - (p/2000003)*2000003
			return q - (q/3)*3
		}
		return i / block
	}

	acc := 0
	switch os.Args[3] {
	case "iface":
		ops := []op{opA{}, opB{}, opC{}}
		for i := 0; i < n; i++ {
			acc = ops[selector(i)].apply(i, acc)
		}
	case "map":
		m := map[int]func(x, acc int) int{
			0: func(x, acc int) int { return acc + 1 },
			1: func(x, acc int) int { return acc + 2*x },
			2: func(x, acc int) int { return acc + 3*x },
		}
		for i := 0; i < n; i++ {
			acc = m[selector(i)](i, acc)
		}
	case "registry":
		// Dense table: a bounds check and one indirect call per call; a missing key does nothing.
		table := [3]func(x, acc int) int{
			func(x, acc int) int { return acc + 1 },
			func(x, acc int) int { return acc + 2*x },
			func(x, acc int) int { return acc + 3*x },
		}
		for i := 0; i < n; i++ {
			k := selector(i)
			if k >= 0 && k < len(table) {
				acc = table[k](i, acc)
			}
		}
	default:
		fmt.Fprintln(os.Stderr, "variant must be iface, map or registry")
		os.Exit(2)
	}
	fmt.Printf("chk 1 %020d\n", acc)
}
