//! Times the capture pipeline on the real screen, the way the daemon runs it (an OLE apartment
//! thread captures, a short-lived thread prepares the next item). Nothing is shown or saved.
//! `cargo run --release -p glint-capture --example stages -- [runs] [pause_ms] [hdr 0|1]`
//! Ends with the median, 95th percentile and slowest run.
use std::time::Instant;

fn main() {
    glint_capture::make_dpi_aware();
    unsafe {
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    let mut args = std::env::args()
        .skip(1)
        .filter_map(|a| a.parse::<u64>().ok());
    let (runs, pause) = (args.next().unwrap_or(5), args.next().unwrap_or(500));
    let hdr = args.next() != Some(0);
    let mut all = Vec::new();
    for n in 0..runs {
        let t = Instant::now();
        let frame = glint_capture::capture_desktop_wgc(hdr);
        let took = t.elapsed();
        all.push(took.as_millis());
        match frame {
            Ok(f) => {
                println!("run {n}: {took:?} ({})", f.notes.join("; "));
                let rects: Vec<_> = f.monitors.iter().map(|m| m.rect).collect();
                std::thread::spawn(move || glint_capture::wgc::prepare(&rects));
            }
            Err(e) => println!("run {n}: {e}"),
        }
        std::thread::sleep(std::time::Duration::from_millis(pause));
    }
    all.sort_unstable();
    println!(
        "summary: {} runs, median {} ms, p95 {} ms, max {} ms",
        all.len(),
        all[all.len() / 2],
        all[all.len() * 95 / 100],
        all[all.len() - 1]
    );
}
