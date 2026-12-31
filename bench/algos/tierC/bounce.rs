// Tier C bounce, Rust twin. Build: rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64. Args: r
struct Random {
    seed: i64,
}

struct Ball {
    x: i64,
    y: i64,
    vx: i64,
    vy: i64,
}

fn next(r: &mut Random) -> i64 {
    r.seed = ((r.seed * 1309) + 13849) & 65535;
    r.seed
}

fn abs(v: i64) -> i64 {
    if v < 0 { 0 - v } else { v }
}

fn bounce(b: &mut Ball) -> bool {
    let mut hit = false;
    b.x += b.vx;
    b.y += b.vy;
    if b.x > 500 {
        b.x = 500;
        b.vx = 0 - abs(b.vx);
        hit = true;
    }
    if b.x < 0 {
        b.x = 0;
        b.vx = abs(b.vx);
        hit = true;
    }
    if b.y > 500 {
        b.y = 500;
        b.vy = 0 - abs(b.vy);
        hit = true;
    }
    if b.y < 0 {
        b.y = 0;
        b.vy = abs(b.vy);
        hit = true;
    }
    hit
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r: i64 = a.get(1).map_or(2000, |s| s.parse().unwrap());
    let mut total = 0i64;
    for _ in 0..r {
        let mut rng = Random { seed: 74755 };
        let mut balls: Vec<Ball> = Vec::with_capacity(100);
        for _ in 0..100 {
            let x = next(&mut rng) % 500;
            let y = next(&mut rng) % 500;
            let vx = next(&mut rng) % 300 - 150;
            let vy = next(&mut rng) % 300 - 150;
            balls.push(Ball { x, y, vx, vy });
        }
        for _ in 0..50 {
            for ball in balls.iter_mut() {
                if bounce(ball) {
                    total += 1;
                }
            }
        }
    }
    println!("chk 1 {:020}", total);
}
