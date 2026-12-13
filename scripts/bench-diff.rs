use std::{hint::black_box, time::Instant};

// Paired batches, alternated order. Percentiles describe batch means, not frame latency.
fn compare<T: Eq + std::fmt::Debug>(label: &str, a: impl Fn() -> T, b: impl Fn() -> T) {
    assert_eq!(a(), b(), "{label}");
    const N: usize = 32;
    fn batch<T>(f: &impl Fn() -> T) -> f64 {
        let now = Instant::now();
        for _ in 0..N { black_box(f()); }
        now.elapsed().as_secs_f64() * 1e6 / N as f64
    }
    batch(&a); batch(&b);
    let mut old = [0.0; 40];
    let mut new = old;
    for i in 0..40 {
        if i % 2 == 0 { old[i] = batch(&a); new[i] = batch(&b); }
        else { new[i] = batch(&b); old[i] = batch(&a); }
    }
    old.sort_by(f64::total_cmp);
    new.sort_by(f64::total_cmp);
    let p = (old[19] + old[20]) / 2.0;
    let q = (new[19] + new[20]) / 2.0;
    println!("{label},{p:.3},{q:.3},{:.3},{:.3},{:.2}", old[37], new[37], (1.0-q/p)*100.0);
}

fn main() {
    let mut seed = 12345u32;
    let mut rand = || { seed = seed.wrapping_mul(1664525).wrapping_add(1013904223); (seed >> 24) as u8 };
    for i in 0..512 {
        let (w,h) = (1 + rand() as usize % 97, 1 + rand() as usize % 65);
        let a: Vec<_> = (0..w*h*2).map(|_| rand()).collect();
        let mut b = a.clone();
        for x in b.iter_mut().skip(i%7).step_by(1 + i%149) { *x ^= [1, 8, 32, 255][i%4]; }
        assert_eq!(baseline::dirty_rects(&a,&b,w,h), candidate::dirty_rects(&a,&b,w,h), "case {i}");
    }
    println!("case,old_median_us,new_median_us,old_p95_us,new_p95_us,saved_pct");
    for h in [170, 240] {
        let w = 320;
        let a: Vec<_> = (0..w*h*2).map(|_| rand()).collect();
        for case in ["idle", "clock", "noise", "fade", "full"] {
            let mut b = a.clone();
            match case {
                "clock" => for y in 40..56 { b[(y*w+120)*2..(y*w+168)*2].fill(255); },
                "noise" => for v in b.iter_mut().skip(1).step_by(62) { *v ^= 1; },
                "fade" => for v in b.iter_mut().skip(1).step_by(2) { *v ^= 1; },
                "full" => for v in &mut b { *v = rand(); },
                _ => ()
            }
            compare(&format!("{w}x{h}-{case}"),
                || baseline::dirty_rects(black_box(&a),black_box(&b),w,h),
                || candidate::dirty_rects(black_box(&a),black_box(&b),w,h));
        }
    }
}
