//! Text and path formatting for the UI.

use std::time::Duration;

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];

/// `12.4 GB`, `872 MB`, `3.21 GB`: binary units like Explorer.
pub fn bytes(n: u64) -> String {
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} B", n)
    } else if value >= 100.0 {
        format!("{:.0} {}", value, UNITS[unit])
    } else if value >= 10.0 {
        format!("{:.1} {}", value, UNITS[unit])
    } else {
        format!("{:.2} {}", value, UNITS[unit])
    }
}

/// `872 MB/s`.
pub fn speed(bytes_per_sec: f64) -> String {
    format!("{}/s", bytes(bytes_per_sec.max(0.0) as u64))
}

/// `00:00:12`; `None` renders as dashes.
pub fn clock(d: Option<Duration>) -> String {
    match d {
        None => "--:--:--".to_string(),
        Some(d) => {
            let total = d.as_secs();
            if total >= 100 * 3600 {
                return "99:59:59+".to_string();
            }
            format!("{:02}:{:02}:{:02}", total / 3600, (total / 60) % 60, total % 60)
        }
    }
}

/// Middle-ellipsis for long paths: `D:\Wallpapers\…\Nature\`.
pub fn shorten_path(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max_chars || max_chars < 8 {
        return path.to_string();
    }
    let head = (max_chars * 2 / 5).max(3);
    let tail = max_chars - head - 1;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

/// A folder path as shown in the header, always ending with a separator.
pub fn folder_label(path: &std::path::Path) -> String {
    let mut s = path.to_string_lossy().into_owned();
    // Strip the verbatim prefix Windows adds to canonical paths.
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    if !s.ends_with('\\') && !s.ends_with('/') {
        s.push(if cfg!(windows) { '\\' } else { '/' });
    }
    s
}

/// Size in logical pixels of the speed graph area in the details panel.
/// The Slint `Path` uses the same numbers as its viewbox, so it maps 1:1.
pub const GRAPH_SIZE: (f32, f32) = (252.0, 62.0);

/// Builds smooth SVG path data for the speed graph in a `w` × `h` space.
/// Returns `(line, area)`; the area path is closed along the bottom edge.
pub fn graph_paths(history: &[f32], w: f32, h: f32) -> (String, String) {
    let (width, height) = (w, h);
    const PAD: f32 = 4.0;

    if history.len() < 2 {
        let y = height - PAD;
        return (format!("M 0 {y} L {width} {y}"), format!("M 0 {y} L {width} {y} L {width} {height} L 0 {height} Z"));
    }
    let peak = history.iter().cloned().fold(0.0f32, f32::max).max(1.0) * 1.12;
    let n = history.len();
    let pts: Vec<(f32, f32)> = history
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = width * i as f32 / (n - 1) as f32;
            let y = height - PAD - (v / peak) * (height - 2.0 * PAD);
            (x, y)
        })
        .collect();

    // Quadratic curve through segment midpoints gives a soft, overshoot-free line.
    let mut d = format!("M {:.2} {:.2}", pts[0].0, pts[0].1);
    for i in 1..n - 1 {
        let (cx, cy) = pts[i];
        let (nx, ny) = pts[i + 1];
        d.push_str(&format!(" Q {:.2} {:.2} {:.2} {:.2}", cx, cy, (cx + nx) / 2.0, (cy + ny) / 2.0));
    }
    let last = pts[n - 1];
    d.push_str(&format!(" L {:.2} {:.2}", last.0, last.1));
    let area = format!("{d} L {width} {height} L 0 {height} Z");
    (d, area)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn formats_sizes() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1024), "1.00 KB");
        assert_eq!(bytes(13_314_398_618), "12.4 GB");
        assert_eq!(bytes(914_358_272), "872 MB");
        assert_eq!(bytes(3_445_000_000), "3.21 GB");
    }

    #[test]
    fn formats_speed() {
        assert_eq!(speed(914_358_272.0), "872 MB/s");
        assert_eq!(speed(-5.0), "0 B/s");
    }

    #[test]
    fn formats_clock() {
        assert_eq!(clock(Some(Duration::from_secs(12))), "00:00:12");
        assert_eq!(clock(Some(Duration::from_secs(3 * 3600 + 7 * 60 + 5))), "03:07:05");
        assert_eq!(clock(None), "--:--:--");
        assert_eq!(clock(Some(Duration::from_secs(400 * 3600))), "99:59:59+");
    }

    #[test]
    fn shortens_long_paths_only() {
        assert_eq!(shorten_path(r"D:\Wallpapers\Nature\", 40), r"D:\Wallpapers\Nature\");
        let long = r"C:\Users\Hamid\Documents\Projects\Rustopy\assets\wallpapers\nature\";
        let s = shorten_path(long, 40);
        assert_eq!(s.chars().count(), 40);
        assert!(s.contains('…'));
        assert!(s.starts_with("C:\\Users\\Hami"));
        assert!(s.ends_with("nature\\"));
    }

    #[test]
    fn folder_labels_end_with_separator_and_drop_verbatim_prefix() {
        let s = folder_label(Path::new(r"\\?\C:\Users\Hamid"));
        assert!(s.starts_with("C:"));
        assert!(s.ends_with('\\') || s.ends_with('/'));
    }

    #[test]
    fn graph_is_well_formed() {
        let (line, area) = graph_paths(&[], 100.0, 40.0);
        assert!(line.starts_with("M 0"));
        assert!(area.ends_with('Z'));
        let hist: Vec<f32> = (0..60).map(|i| 500.0 + (i as f32 * 0.4).sin() * 100.0).collect();
        let (line, area) = graph_paths(&hist, 100.0, 40.0);
        assert!(line.starts_with("M 0.00"));
        assert_eq!(line.matches('Q').count(), 58);
        assert!(area.contains("L 100 40 L 0 40 Z"));
    }
}
