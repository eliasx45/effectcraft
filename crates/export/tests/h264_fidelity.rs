//! Headless H.264 MP4s must be right without an ffmpeg remux (Kallaway clones, 30 Nov 2026: 102
//! `_raw` renders remuxed): the colour description in the container as well as the stream, an
//! ffmpeg-style track timescale, and a picture that matches the comp's own pixels, key frames
//! included.
//!
//! The comp is a still test pattern, 960×540 at 30 fps: a near-black ramp (bars of 0…16), 3 px
//! dot grids (20 on 0, and 255 on 16) and 75 % colour bars. Single-pass rate control coded the
//! opening key frame coarsely (each 2 s keyframe group restarted it), so the dot grids lost their
//! contrast there (mean error 3.3/255, max 17/255 on the bright grid; the dim grid's dots nearly
//! vanished) and only came back over the next frames.

use std::path::{Path, PathBuf};
use std::process::Command;

use effectcraft_color::Label;
use effectcraft_export::render_queue::{OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_export::{Job, export};
use effectcraft_media::MediaPool;
use effectcraft_project::{Comp, ItemKind, LayerSource, Project, build};
use effectcraft_time::FrameRate;

const W: u32 = 960;
const H: u32 = 540;
const FRAMES: i64 = 30;

fn out_dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-out/export").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("mkdir");
    d
}

/// Pattern regions: (name, x0, y0, x1, y1).
const REGIONS: [(&str, u32, u32, u32, u32); 4] =
    [("ramp", 0, 0, 952, 180), ("dots20", 0, 180, 480, 360), ("dots255", 480, 180, 960, 360), ("bars", 0, 360, 960, 540)];

/// The test pattern (8-bit RGB).
fn pattern() -> image::RgbImage {
    const BARS: [[u8; 3]; 8] = [[191, 191, 191], [191, 191, 0], [0, 191, 191], [0, 191, 0], [191, 0, 191], [191, 0, 0], [0, 0, 191], [0, 0, 0]];
    image::RgbImage::from_fn(W, H, |x, y| {
        let v = if y < 180 {
            (x / 56).min(16) as u8
        } else if y < 360 && x < 480 {
            if x % 9 < 3 && (y - 180) % 9 < 3 { 20 } else { 0 }
        } else if y < 360 {
            if (x - 480) % 6 < 3 && (y - 180) % 6 < 3 { 255 } else { 16 }
        } else {
            return image::Rgb(BARS[(x / 120) as usize]);
        };
        image::Rgb([v, v, v])
    })
}

/// (max, mean) absolute error of `got` against `want` in a region, over R, G and B.
fn error(want: &image::RgbImage, got: &image::RgbImage, (x0, y0, x1, y1): (u32, u32, u32, u32)) -> (u8, f64) {
    let (mut max, mut sum, mut n) = (0u8, 0u64, 0u64);
    for y in y0..y1 {
        // (colour bars: inside each bar; its edges share chroma with the next bar)
        for x in (x0..x1).filter(|x| y0 < 360 || (4..116).contains(&(x % 120))) {
            for c in 0..3 {
                let d = want.get_pixel(x, y)[c].abs_diff(got.get_pixel(x, y)[c]);
                max = max.max(d);
                sum += u64::from(d);
                n += 1;
            }
        }
    }
    (max, sum as f64 / n.max(1) as f64)
}

/// Frame `k` decoded by ffmpeg with exact conversion (its default fast conversion is itself off
/// by up to 2/255 on near-blacks at some widths), or `None` without ffmpeg.
fn ffmpeg_frame(path: &Path, k: i64) -> Option<image::RgbImage> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args([
            "-vf",
            &format!("select=eq(n\\,{k}),scale=flags=accurate_rnd+full_chroma_int+bitexact"),
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    image::RgbImage::from_raw(W, H, out.stdout)
}

/// Frame `k` decoded by our own decoder.
fn our_frame(path: &Path, k: i64) -> image::RgbImage {
    let f = effectcraft_media::probe(path).expect("probe");
    let img = MediaPool::new().frame_at(&f, f.frame_rate.tick_of(k)).expect("decode");
    image::RgbImage::from_fn(W, H, |x, y| {
        let p = img.data[img.idx(x, y)];
        image::Rgb([0, 1, 2].map(|c| (p[c].clamp(0.0, 1.0) * 255.0).round() as u8))
    })
}

#[test]
fn h264_matches_the_comp_with_bt709_tags_and_ffmpeg_timescale() {
    let d = out_dir("h264-fidelity");
    let src = pattern();
    let png = d.join("pattern.png");
    src.save(&png).expect("save pattern");
    let rate = FrameRate::new(30, 1);
    let mut p = Project::default();
    let comp = Comp::new(W, H, rate, rate.tick_of(FRAMES));
    let f = effectcraft_media::probe(&png).expect("probe pattern");
    let fid = p.add_item("pattern.png", Label::SeaFoam, None, ItemKind::Footage(f));
    let mut comp = comp;
    comp.layers.push(build::layer(&mut p, &comp, "pattern", LayerSource::Footage { item: fid }, (W, H), None));
    let cid = p.add_item("Pattern", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let pool = MediaPool::new();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    // The output module's default bitrate (the clones' renders used it too).
    let om = OutputModule::for_format(OutputFormat::H264);
    let path = d.join("pattern.mp4");
    let ps = path.to_string_lossy().to_string();
    let job = Job {
        project: &p,
        footage: &pool,
        expr: None,
        accel: None,
        comp: cid,
        settings: &settings,
        output: &om,
        path: &ps,
        sink: None,
        options: Default::default(),
        nested_switches: true,
    };
    export(&job, &mut |_| true).expect("export");

    // The container: BT.709 limited range in `colr`, ffmpeg's timescale for 30 fps (15 360).
    let bytes = std::fs::read(&path).expect("read movie");
    let mp4 = filmcraft_isobmff::open(bytes.as_slice()).expect("demux");
    let t = mp4.tracks.iter().find(|t| t.kind == filmcraft_isobmff::TrackKind::Video).expect("video track");
    assert_eq!(t.timescale, 15_360, "track timescale");
    assert_eq!(t.samples.len() as i64, FRAMES);
    let v = t.entries[0].video.as_ref().expect("visual entry");
    assert_eq!(v.color, Some(filmcraft_isobmff::ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false }), "colr");

    // The picture, on the opening key frame and on the last frame: our own decoder, and ffmpeg
    // (exact conversion) when it is installed.
    for k in [0, FRAMES - 1] {
        let mut decoders = vec![("ours", our_frame(&path, k))];
        decoders.extend(ffmpeg_frame(&path, k).map(|f| ("ffmpeg", f)));
        for (who, got) in decoders {
            for (name, x0, y0, x1, y1) in REGIONS {
                // (inside each region: 4:2:0 chroma is shared across the region seams)
                let (max, mean) = error(&src, &got, (x0 + 4, y0 + 4, x1 - 4, y1 - 4));
                eprintln!("frame {k} {who} {name}: max {max}, mean {mean:.3}");
                // 4:2:0 limited-range 8-bit can't be exact: one level on a few near-black levels
                // (single-pass rate control: max 17 and mean 3.3 on the bright dot grid's key frame).
                let (max_ok, mean_ok) = match name {
                    "ramp" => (2, 0.4),
                    "bars" => (4, 0.6),
                    _ => (6, 1.0),
                };
                assert!(max <= max_ok && mean <= mean_ok, "frame {k} ({who}) {name}: max {max} (≤ {max_ok}), mean {mean:.3} (≤ {mean_ok})");
            }
            // The near-black ramp: every bar within one level of its value.
            for b in 0..17u32 {
                let (mut s, mut n) = (0u64, 0u64);
                for y in 20..160 {
                    for x in b * 56 + 8..b * 56 + 48 {
                        s += u64::from(got.get_pixel(x, y)[1]);
                        n += 1;
                    }
                }
                let mean = s as f64 / n as f64;
                assert!((mean - f64::from(b)).abs() <= 1.0, "frame {k} ({who}): ramp bar {b} decodes to {mean:.2}");
            }
        }
    }
}
