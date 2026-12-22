use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
};

pub const HELP: &str = "livebg 1.1.0\nUsage: livebg -i FILE [-o OUTPUT] [--fit cover|contain|stretch] [--ping-pong]\n       livebg --list-outputs\n\n  -i, --input FILE       Local video to loop\n  -o, --output NAME      Output name; repeat for multiple (default: all)\n  --fit MODE             cover (default), contain, or stretch\n  --hwdec MODE           auto-safe (default) or no; also accepts mpv modes\n  --ping-pong            Alternate forward and reverse playback (experimental)\n  --no-auto-pause        Keep decoding when all frame callbacks stall\n  --list-outputs         Print available Wayland output names\n  -h, --help             Show help\n  -V, --version          Show version\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fit {
    Cover,
    Contain,
    Stretch,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub input: Option<PathBuf>,
    pub outputs: Vec<String>,
    pub fit: Fit,
    pub hwdec: String,
    pub auto_pause: bool,
    pub ping_pong: bool,
    pub list: bool,
}
pub enum Mode {
    Run(Options),
    Help,
    Version,
}
impl Options {
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Mode, String> {
        let mut args = args.into_iter();
        let mut opt = Self {
            input: None,
            outputs: vec![],
            fit: Fit::Cover,
            hwdec: "auto-safe".into(),
            auto_pause: true,
            ping_pong: false,
            list: false,
        };
        while let Some(arg) = args.next() {
            let a = arg.to_str().ok_or("Invalid option encoding")?;
            let mut value = || args.next().ok_or_else(|| format!("{a} requires a value"));
            match a {
                "-h" | "--help" => return Ok(Mode::Help),
                "-V" | "--version" => return Ok(Mode::Version),
                "-i" | "--input" => {
                    if opt.input.is_some() {
                        return Err("Specify one input file".into());
                    }
                    opt.input = Some(PathBuf::from(value()?));
                }
                "-o" | "--output" => {
                    let name = value()?.into_string().map_err(|_| "Invalid output name")?;
                    if name.is_empty() {
                        return Err("Empty output name".into());
                    }
                    if !opt.outputs.contains(&name) {
                        opt.outputs.push(name);
                    }
                }
                "--fit" => {
                    opt.fit = match value()?.as_os_str().to_str() {
                        Some("cover") => Fit::Cover,
                        Some("contain") => Fit::Contain,
                        Some("stretch") => Fit::Stretch,
                        _ => return Err("Use cover, contain or stretch".into()),
                    }
                }
                "--hwdec" => {
                    opt.hwdec = value()?.into_string().map_err(|_| "Invalid hwdec mode")?
                }
                "--no-auto-pause" => opt.auto_pause = false,
                "--ping-pong" => opt.ping_pong = true,
                "--list-outputs" => opt.list = true,
                _ if !a.starts_with('-') && opt.input.is_none() => {
                    opt.input = Some(PathBuf::from(OsStr::new(a)))
                }
                _ => return Err(format!("Unknown argument: {a}")),
            }
        }
        if !opt.list && opt.input.is_none() {
            return Err("Specify a video with -i FILE".into());
        }
        Ok(Mode::Run(opt))
    }
}

/// Source and destination rectangles, in bottom-left GL coordinates.
pub fn rectangles(src: (i32, i32), dst: (i32, i32), fit: Fit) -> ([i32; 4], [i32; 4]) {
    let (sw, sh) = src;
    let (dw, dh) = dst;
    let mut s = [0, 0, sw, sh];
    let mut d = [0, 0, dw, dh];
    let video = f64::from(sw) / f64::from(sh);
    let screen = f64::from(dw) / f64::from(dh);
    let centered = |full: i32, n: i32| {
        let n = n.clamp(1, full);
        let a = (full - n) / 2;
        (a, a + n)
    };
    match fit {
        Fit::Stretch => {}
        Fit::Cover if video > screen => {
            let (a, b) = centered(sw, (f64::from(sh) * screen).round() as i32);
            s[0] = a;
            s[2] = b;
        }
        Fit::Cover => {
            let (a, b) = centered(sh, (f64::from(sw) / screen).round() as i32);
            s[1] = a;
            s[3] = b;
        }
        Fit::Contain if video > screen => {
            let (a, b) = centered(dh, (f64::from(dw) / video).round() as i32);
            d[1] = a;
            d[3] = b;
        }
        Fit::Contain => {
            let (a, b) = centered(dw, (f64::from(dh) * video).round() as i32);
            d[0] = a;
            d[2] = b;
        }
    }
    (s, d)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<Options, String> {
        match Options::parse(args.iter().map(OsString::from))? {
            Mode::Run(o) => Ok(o),
            _ => panic!("not run"),
        }
    }
    #[test]
    fn defaults() {
        let o = parse(&["-i", "test.mp4"]).unwrap();
        assert_eq!(o.fit, Fit::Cover);
        assert!(o.outputs.is_empty());
        assert!(o.auto_pause);
        assert!(!o.ping_pong);
    }
    #[test]
    fn ping_pong_opt_in() {
        let o = parse(&["-i", "test.mp4", "--ping-pong"]).unwrap();
        assert!(o.ping_pong);
        assert!(o.auto_pause);
    }
    #[test]
    fn multiple_outputs() {
        let o = parse(&[
            "-i", "a b.mp4", "-o", "DP-1", "-o", "HDMI-A-1", "-o", "DP-1",
        ])
        .unwrap();
        assert_eq!(o.outputs, ["DP-1", "HDMI-A-1"]);
    }
    #[test]
    fn invalid_args() {
        for args in [
            vec![],
            vec!["-i"],
            vec!["--fit", "bad"],
            vec!["--unknown"],
            vec!["-i", "a", "-i", "b"],
        ] {
            assert!(parse(&args).is_err());
        }
    }
    #[test]
    fn list_without_input() {
        assert!(parse(&["--list-outputs"]).unwrap().list);
    }
    #[test]
    fn cover_landscape() {
        assert_eq!(
            rectangles((1920, 1080), (1000, 1000), Fit::Cover),
            ([420, 0, 1500, 1080], [0, 0, 1000, 1000])
        );
    }
    #[test]
    fn cover_portrait() {
        assert_eq!(
            rectangles((1000, 2000), (1600, 800), Fit::Cover),
            ([0, 750, 1000, 1250], [0, 0, 1600, 800])
        );
    }
    #[test]
    fn contain_landscape() {
        assert_eq!(
            rectangles((2000, 1000), (1000, 1000), Fit::Contain),
            ([0, 0, 2000, 1000], [0, 250, 1000, 750])
        );
    }
    #[test]
    fn contain_portrait() {
        assert_eq!(
            rectangles((1000, 2000), (1000, 1000), Fit::Contain),
            ([0, 0, 1000, 2000], [250, 0, 750, 1000])
        );
    }
    #[test]
    fn stretch() {
        assert_eq!(
            rectangles((1920, 1080), (1000, 1000), Fit::Stretch),
            ([0, 0, 1920, 1080], [0, 0, 1000, 1000])
        );
    }
}
