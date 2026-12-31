// Tier B bfs-dijkstra, Go twin. Build: go build. Args: V D R
package main

import (
	"fmt"
	"os"
	"strconv"
)

func siftUp(h []int64, i int) {
	for i > 0 {
		p := (i - 1) / 2
		if h[p] <= h[i] {
			return
		}
		h[p], h[i] = h[i], h[p]
		i = p
	}
}

func siftDown(h []int64, n int) {
	i := 0
	for {
		l := 2*i + 1
		if l >= n {
			return
		}
		c := l
		if l+1 < n && h[l+1] < h[l] {
			c = l + 1
		}
		if h[c] >= h[i] {
			return
		}
		h[c], h[i] = h[i], h[c]
		i = c
	}
}

func bfs(s, d int, dst []int64, dist []int64, q []int64) int64 {
	for i := range dist {
		dist[i] = -1
	}
	dist[s] = 0
	q[0] = int64(s)
	head, tail := 0, 1
	for head < tail {
		u := int(q[head])
		head++
		for e := 0; e < d; e++ {
			w := int(dst[u*d+e])
			if dist[w] < 0 {
				dist[w] = dist[u] + 1
				q[tail] = int64(w)
				tail++
			}
		}
	}
	var sum int64
	for _, x := range dist {
		if x >= 0 {
			sum += x
		}
	}
	return sum
}

func dijkstra(s, d int, dst, wt, best, h []int64) int64 {
	for i := range best {
		best[i] = -1
	}
	best[s] = 0
	h[0] = int64(s)
	hn := 1
	for hn > 0 {
		k := h[0]
		hn--
		if hn > 0 {
			h[0] = h[hn]
			siftDown(h, hn)
		}
		dd := k / 1048576
		u := int(k % 1048576)
		if dd <= best[u] {
			for e := 0; e < d; e++ {
				v := int(dst[u*d+e])
				nd := dd + wt[u*d+e]
				if best[v] < 0 || nd < best[v] {
					best[v] = nd
					h[hn] = nd*1048576 + int64(v)
					siftUp(h, hn)
					hn++
				}
			}
		}
	}
	var sum int64
	for _, x := range best {
		if x >= 0 {
			sum += x
		}
	}
	return sum
}

func main() {
	v, d, r := 20000, 8, 20
	if len(os.Args) > 1 {
		v, _ = strconv.Atoi(os.Args[1])
	}
	if len(os.Args) > 2 {
		d, _ = strconv.Atoi(os.Args[2])
	}
	if len(os.Args) > 3 {
		r, _ = strconv.Atoi(os.Args[3])
	}
	dst := make([]int64, v*d)
	wt := make([]int64, v*d)
	x := int64(12345)
	for u := 0; u < v; u++ {
		for e := 0; e < d; e++ {
			x = (x*1103515245 + 12345) % 2147483648
			dst[u*d+e] = (x / 16) % int64(v)
			x = (x*1103515245 + 12345) % 2147483648
			wt[u*d+e] = (x/16)%100 + 1
		}
	}
	dist := make([]int64, v)
	q := make([]int64, v)
	best := make([]int64, v)
	h := make([]int64, v*d+1)
	var bsum, dsum int64
	for s := 0; s < r; s++ {
		bsum += bfs(s, d, dst, dist, q)
		dsum += dijkstra(s, d, dst, wt, best, h)
	}
	fmt.Printf("chk 1 %020d\n", bsum*10000000000+dsum)
}
