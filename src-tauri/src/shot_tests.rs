use super::{commit_frame_baseline, render, RepeatShot};
use base64::Engine;
use std::{hint::black_box, time::Instant};

fn fixture(w: u32, h: u32, channels: usize, noise: bool) -> Vec<u8> {
    let mut png = Vec::new();
    let mut enc = png::Encoder::new(&mut png, w, h);
    enc.set_color(if channels == 3 { png::ColorType::Rgb } else { png::ColorType::Rgba });
    let mut seed = 42u32;
    let pixels: Vec<u8> = (0..w as usize * h as usize * channels).map(|i| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        if noise { (seed >> 24) as u8 } else { (i / 64) as u8 }
    }).collect();
    enc.write_header().unwrap().write_image_data(&pixels).unwrap();
    png
}

// 2b7ffb6 的整帧 RGBA 缓冲 + 逐像素大端打包；只用于有效 RGB/RGBA 8 位测试输入。
fn original(bytes: &[u8]) -> Vec<u8> {
    let mut r = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
    let mut buf = vec![0; (r.info().width * r.info().height * 4) as usize];
    let info = r.next_frame(&mut buf).unwrap();
    let mut out = vec![0; (info.width * info.height * 2) as usize];
    let data = &buf[..info.buffer_size()];
    let mut write = |i: usize, p: &[u8]| {
        let v = ((p[0] as u16 & 0xf8) << 8) | ((p[1] as u16 & 0xfc) << 3) | (p[2] as u16 >> 3);
        out[i * 2] = (v >> 8) as u8;
        out[i * 2 + 1] = v as u8;
    };
    match info.color_type {
        png::ColorType::Rgb => {
            for (i, p) in data.chunks_exact(3).enumerate() { write(i, p); }
        }
        png::ColorType::Rgba => {
            for (i, p) in data.chunks_exact(4).enumerate() { write(i, p); }
        }
        _ => panic!("unexpected fixture"),
    }
    out
}

#[test]
fn rows_match_original() {
    for (w, h) in [(1, 1), (17, 13), (320, 170), (320, 240)] {
        for channels in [3, 4] {
            for noise in [false, true] {
                let bytes = fixture(w, h, channels, noise);
                assert_eq!(render::png_to_rgb565(&bytes).unwrap(), (original(&bytes), w, h));
                assert!(render::png_to_rgb565(&bytes[..bytes.len()/2]).is_err());
            }
        }
    }
}

#[test]
fn repeat_requires_valid_baseline_and_exact_bytes() {
    let mut cache = RepeatShot::default();
    let mut prev = vec![1, 2];
    assert!(!cache.matches("", &prev, false));
    cache.remember("abcd".into(), true);
    assert!(cache.matches("abcd", &prev, false) && cache.black);
    assert!(!cache.matches("abce", &prev, false));
    assert!(!cache.matches("abcd", &prev, true));
    commit_frame_baseline(&mut prev, vec![3, 4], "timeout");
    assert!(!cache.matches("abcd", &prev, false));
    cache.remember("x".repeat(65537), false);
    assert_eq!(cache.data.capacity(), 0);
}

#[test]
#[ignore = "manual CPU benchmark; run with --ignored --nocapture"]
fn bench_shots() {
    for h in [170, 240] {
        for noise in [false, true] {
            let bytes = fixture(320, h, 4, noise);
            let text = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let prev = original(&bytes);
            let mut cache = RepeatShot::default();
            cache.remember(text.clone(), false);
            let mut samples = [vec![], vec![], vec![]];
            for round in 0..23 {
                for k in 0..3 {
                    let mode = (round + k) % 3;
                    let start = Instant::now();
                    for _ in 0..16 {
                        let data = black_box(text.as_str());
                        if mode == 2 && cache.matches(data, &prev, false) { continue; }
                        let png = render::decode_b64(data).unwrap();
                        black_box(if mode == 0 { original(&png) } else { render::png_to_rgb565(&png).unwrap().0 });
                    }
                    if round >= 3 { samples[mode].push(start.elapsed().as_nanos() / 16); }
                }
            }
            println!("320x{h} noise={noise} b64={} median/p95 ns [original, row, repeat]: {:?}", text.len(), samples.map(|mut s| { s.sort(); (s[9], s[18]) }));
        }
    }
}
