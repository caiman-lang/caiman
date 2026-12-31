// Tier B levenshtein, Go twin. Build: go build. Args: L P
package main

import (
	"fmt"
	"os"
	"strconv"
)

func min2(a, b int64) int64 {
	if a < b {
		return a
	}
	return b
}

func lev(d, s, t []int64, l int) int64 {
	for j := 0; j <= l; j++ {
		d[j] = int64(j)
	}
	for i := 1; i <= l; i++ {
		cur := (i % 2) * (l + 1)
		prev := ((i - 1) % 2) * (l + 1)
		d[cur] = int64(i)
		for k := 1; k <= l; k++ {
			var cost int64 = 1
			if s[i-1] == t[k-1] {
				cost = 0
			}
			up := d[prev+k] + 1
			left := d[cur+k-1] + 1
			diag := d[prev+k-1] + cost
			d[cur+k] = min2(min2(up, left), diag)
		}
	}
	return d[(l%2)*(l+1)+l]
}

func main() {
	l, p := 2000, 5
	if len(os.Args) > 1 {
		l, _ = strconv.Atoi(os.Args[1])
	}
	if len(os.Args) > 2 {
		p, _ = strconv.Atoi(os.Args[2])
	}
	s := make([]int64, l)
	t := make([]int64, l)
	d := make([]int64, 2*(l+1))
	x := int64(12345)
	var total int64
	for q := 0; q < p; q++ {
		for i := 0; i < l; i++ {
			x = (x*1103515245 + 12345) % 2147483648
			s[i] = (x / 65536) % 4
		}
		for i := 0; i < l; i++ {
			x = (x*1103515245 + 12345) % 2147483648
			t[i] = (x / 65536) % 4
		}
		total += lev(d, s, t, l)
	}
	fmt.Printf("chk 1 %020d\n", total)
}
