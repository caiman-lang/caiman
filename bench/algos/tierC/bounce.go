// Tier C bounce, Go twin. Build: go build. Args: r
package main

import (
	"fmt"
	"os"
	"strconv"
)

type Random struct {
	seed int64
}

type Ball struct {
	x, y, vx, vy int64
}

func next(r *Random) int64 {
	r.seed = ((r.seed * 1309) + 13849) & 65535
	return r.seed
}

func abs(v int64) int64 {
	if v < 0 {
		return 0 - v
	}
	return v
}

func bounce(b *Ball) bool {
	hit := false
	b.x += b.vx
	b.y += b.vy
	if b.x > 500 {
		b.x = 500
		b.vx = 0 - abs(b.vx)
		hit = true
	}
	if b.x < 0 {
		b.x = 0
		b.vx = abs(b.vx)
		hit = true
	}
	if b.y > 500 {
		b.y = 500
		b.vy = 0 - abs(b.vy)
		hit = true
	}
	if b.y < 0 {
		b.y = 0
		b.vy = abs(b.vy)
		hit = true
	}
	return hit
}

func main() {
	r := int64(2000)
	if len(os.Args) > 1 {
		r, _ = strconv.ParseInt(os.Args[1], 10, 64)
	}
	var total int64
	for rep := int64(0); rep < r; rep++ {
		rng := Random{seed: 74755}
		balls := make([]Ball, 0, 100)
		for k := 0; k < 100; k++ {
			x := next(&rng) % 500
			y := next(&rng) % 500
			vx := next(&rng)%300 - 150
			vy := next(&rng)%300 - 150
			balls = append(balls, Ball{x: x, y: y, vx: vx, vy: vy})
		}
		for s := 0; s < 50; s++ {
			for i := range balls {
				if bounce(&balls[i]) {
					total++
				}
			}
		}
	}
	fmt.Printf("chk 1 %020d\n", total)
}
