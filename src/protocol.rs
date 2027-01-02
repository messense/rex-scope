use anyhow::{Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

const ESC: &str = "\x1b";
const ST: &str = "\x1b\\";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Osc7501State {
    #[default]
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Clear,
}

impl Osc7501State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Osc7501BlockedKind {
    Permission,
    Question,
    Auth,
}

impl Osc7501BlockedKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProgramStatusReport {
    pub state: Osc7501State,
    pub id: Option<String>,
    pub kind: Option<Osc7501BlockedKind>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

fn strip_control_chars(input: &str) -> String {
    input.chars().filter(|c| !c.is_control()).collect()
}

fn sanitize_token_field(input: &str) -> String {
    input
        .chars()
        .filter(|c| !c.is_control() && *c != ':' && *c != ';')
        .collect()
}

/// Encodes a Rex OSC 7501 Program Status Protocol report.
///
/// Format: `ESC ] 7501 ; key=value:key=value... ESC \`
/// Control characters are stripped from all fields, and `title`/`msg` are encoded
/// as standard base64 UTF-8 so Rex never discards the report.
pub fn encode_osc7501(report: &ProgramStatusReport) -> String {
    let mut parts = Vec::with_capacity(7);
    parts.push(format!("state={}", report.state.as_str()));

    if let Some(id) = &report.id {
        let clean = sanitize_token_field(id);
        if !clean.is_empty() {
            parts.push(format!("id={clean}"));
        }
    }

    if let Some(kind) = report.kind {
        parts.push(format!("kind={}", kind.as_str()));
    }

    if let Some(progress) = report.progress {
        parts.push(format!("progress={}", progress.min(100)));
    }

    if let Some(app) = &report.app {
        let clean = sanitize_token_field(app);
        if !clean.is_empty() {
            parts.push(format!("app={clean}"));
        }
    }

    if let Some(title) = &report.title {
        let clean = strip_control_chars(title);
        if !clean.is_empty() {
            parts.push(format!("title={}", STANDARD.encode(clean.as_bytes())));
        }
    }

    if let Some(msg) = &report.msg {
        let clean = strip_control_chars(msg);
        if !clean.is_empty() {
            parts.push(format!("msg={}", STANDARD.encode(clean.as_bytes())));
        }
    }

    format!("{ESC}]7501;{}{ST}", parts.join(":"))
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

/// Encodes a Rex OSC 7577 Program Resume Protocol registration sequence.
///
/// Format:
/// `ESC ] 7577 ; pid=<pid>:time=<unix_time>:argv=<b64,b64,...>[:cwd=<b64>]:mac=<sha256_hex> ESC \`
/// where `mac` is the lowercase 64-char hex SHA-256 of `<body_before_mac>:<token>`.
pub fn encode_osc7577_resume(
    pid: u32,
    unix_time: u64,
    argv: &[String],
    cwd: Option<&str>,
    token: &str,
) -> Result<String> {
    if argv.is_empty() {
        bail!("OSC 7577 resume requires at least one argv element");
    }
    if token.is_empty() {
        bail!("OSC 7577 resume requires a non-empty token");
    }

    let encoded_argv: Vec<String> = argv
        .iter()
        .map(|arg| STANDARD.encode(arg.as_bytes()))
        .collect();

    let mut body = format!("pid={pid}:time={unix_time}:argv={}", encoded_argv.join(","));
    if let Some(dir) = cwd {
        body.push_str(":cwd=");
        body.push_str(&STANDARD.encode(dir.as_bytes()));
    }

    let mac = sha256_hex(&format!("{body}:{token}"));
    Ok(format!("{ESC}]7577;{body}:mac={mac}{ST}"))
}

/// Encodes a Rex OSC 7577 Program Resume Protocol clear sequence.
pub fn encode_osc7577_clear(pid: u32, unix_time: u64, token: &str) -> String {
    let body = format!("pid={pid}:time={unix_time}:clear=1");
    let mac = sha256_hex(&format!("{body}:{token}"));
    format!("{ESC}]7577;{body}:mac={mac}{ST}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

fn parse_x11_channel(hex_str: &str) -> Option<u8> {
    let len = hex_str.len();
    if !(1..=4).contains(&len) || !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u16::from_str_radix(hex_str, 16).ok()?;
    let scaled = match len {
        1 => ((val << 4) | val) as u8,
        2 => val as u8,
        3 => (val >> 4) as u8,
        4 => (val >> 8) as u8,
        _ => unreachable!(),
    };
    Some(scaled)
}

/// Parses an OSC 10/11 color query reply containing `rgb:rrrr/gggg/bbbb` (1–4 hex digits per channel).
pub fn parse_osc_color_reply(reply: &str) -> Option<Rgb> {
    let idx = reply.find("rgb:")?;
    let rest = &reply[idx + 4..];
    let payload: String = rest
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '/')
        .collect();
    let mut parts = payload.split('/');
    let r = parse_x11_channel(parts.next()?)?;
    let g = parse_x11_channel(parts.next()?)?;
    let b = parse_x11_channel(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(Rgb { r, g, b })
}

/// Returns `true` when the perceived luminance of `bg` indicates a light theme background.
pub fn is_light_bg(bg: Rgb) -> bool {
    let luma = 0.2126 * f32::from(bg.r) + 0.7152 * f32::from(bg.g) + 0.0722 * f32::from(bg.b);
    luma > 127.5
}

/// Alpha-blends `overlay` over `base` using `alpha` clamped to `[0.0, 1.0]`.
pub fn blend(base: Rgb, overlay: Rgb, alpha: f32) -> Rgb {
    let a = alpha.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let mix = |b: u8, o: u8| -> u8 {
        (f32::from(b) * inv + f32::from(o) * a)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgb {
        r: mix(base.r, overlay.r),
        g: mix(base.g, overlay.g),
        b: mix(base.b, overlay.b),
    }
}

/// Returns `true` when `stream` contains a Kitty Graphics Protocol `OK` reply
/// for the startup probe query id `i=31` (`ESC _ G i=31 ; OK ST` or BEL-terminated).
pub fn parse_kitty_graphics_ok(stream: &str) -> bool {
    let mut rest = stream;
    while let Some(start) = rest.find("\x1b_G") {
        let after_intro = &rest[start + 3..];
        let st_pos = after_intro.find("\x1b\\");
        let bel_pos = after_intro.find('\x07');
        let (term_pos, term_len) = match (st_pos, bel_pos) {
            (Some(s), Some(b)) if s < b => (s, 2),
            (Some(_), Some(b)) => (b, 1),
            (Some(s), None) => (s, 2),
            (None, Some(b)) => (b, 1),
            (None, None) => break,
        };

        let payload = &after_intro[..term_pos];
        if let Some((params, message)) = payload.split_once(';')
            && message == "OK"
            && params.split(',').any(|kv| kv == "i=31")
        {
            return true;
        }
        rest = &after_intro[term_pos + term_len..];
    }
    false
}

/// Parses a `CSI 16 t` cell-pixel-size reply (`ESC [ 6 ; <height_px> ; <width_px> t`)
/// and returns `Some((width_px, height_px))` when both dimensions are non-zero.
pub fn parse_csi_16t_cell_size(stream: &str) -> Option<(u16, u16)> {
    let mut rest = stream;
    while let Some(start) = rest.find("\x1b[6;") {
        let after_intro = &rest[start + 4..];
        let bytes = after_intro.as_bytes();
        let mut idx = 0;
        while idx < bytes.len() && (bytes[idx].is_ascii_digit() || bytes[idx] == b';') {
            idx += 1;
        }
        if idx < bytes.len() && bytes[idx] == b't' {
            let body = &after_intro[..idx];
            let mut parts = body.split(';');
            if let (Some(h_str), Some(w_str), None) = (parts.next(), parts.next(), parts.next())
                && let (Ok(height_px), Ok(width_px)) = (h_str.parse::<u16>(), w_str.parse::<u16>())
                && width_px > 0
                && height_px > 0
            {
                return Some((width_px, height_px));
            }
            rest = &after_intro[idx + 1..];
        } else {
            rest = after_intro;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc7501_encodes_all_fields_and_strips_control_chars() {
        let report = ProgramStatusReport {
            state: Osc7501State::Blocked,
            id: Some("rev_1234\x1b:bad;".to_string()),
            kind: Some(Osc7501BlockedKind::Question),
            progress: Some(150),
            app: Some("rex-scope\n".to_string()),
            title: Some("Review\x07 Ready\n".to_string()),
            msg: Some("2 threads\x1b[31m waiting\r\n".to_string()),
        };

        let encoded = encode_osc7501(&report);
        assert!(encoded.starts_with("\x1b]7501;"));
        assert!(encoded.ends_with("\x1b\\"));

        let inner = &encoded["\x1b]7501;".len()..encoded.len() - "\x1b\\".len()];
        assert!(
            !inner.chars().any(|c| c.is_control()),
            "inner payload must not contain control chars: {inner:?}"
        );

        let expected_title = STANDARD.encode("Review Ready".as_bytes());
        let expected_msg = STANDARD.encode("2 threads[31m waiting".as_bytes());
        assert_eq!(
            inner,
            format!(
                "state=blocked:id=rev_1234bad:kind=question:progress=100:app=rex-scope:title={expected_title}:msg={expected_msg}"
            )
        );
    }

    #[test]
    fn osc7501_clear_minimal() {
        let report = ProgramStatusReport {
            state: Osc7501State::Clear,
            ..Default::default()
        };
        assert_eq!(encode_osc7501(&report), "\x1b]7501;state=clear\x1b\\");
    }

    #[test]
    fn osc7577_resume_exact_sha256_mac_vector() {
        let argv = vec![
            "rex-scope".to_string(),
            "--review".to_string(),
            "rev_deadbeef".to_string(),
        ];
        let cwd = Some("/tmp/my repo");
        let token = "secret-token-123";
        let seq = encode_osc7577_resume(4242, 1_700_000_000, &argv, cwd, token).unwrap();

        let expected_argv = format!(
            "{},{},{}",
            STANDARD.encode("rex-scope"),
            STANDARD.encode("--review"),
            STANDARD.encode("rev_deadbeef"),
        );
        let expected_cwd = STANDARD.encode("/tmp/my repo");
        let expected_body = format!("pid=4242:time=1700000000:argv={expected_argv}:cwd={expected_cwd}");

        let mut hasher = Sha256::new();
        hasher.update(format!("{expected_body}:{token}").as_bytes());
        let expected_mac = hex::encode(hasher.finalize());
        assert_eq!(expected_mac.len(), 64);

        assert_eq!(seq, format!("\x1b]7577;{expected_body}:mac={expected_mac}\x1b\\"));
    }

    #[test]
    fn osc7577_resume_rejects_empty_argv_or_token() {
        assert!(encode_osc7577_resume(1, 1, &[], None, "tok").is_err());
        assert!(encode_osc7577_resume(1, 1, &["cmd".into()], None, "").is_err());
    }

    #[test]
    fn osc7577_clear_exact_sha256_mac_vector() {
        let seq = encode_osc7577_clear(99, 1_700_000_001, "tok");
        let body = "pid=99:time=1700000001:clear=1";
        let expected_mac = sha256_hex(&format!("{body}:tok"));
        assert_eq!(seq, format!("\x1b]7577;{body}:mac={expected_mac}\x1b\\"));
    }

    #[test]
    fn parse_osc_color_replies_all_channel_widths() {
        assert_eq!(
            parse_osc_color_reply("\x1b]11;rgb:1e1e/2222/2a2a\x1b\\"),
            Some(Rgb::new(0x1e, 0x22, 0x2a))
        );
        assert_eq!(
            parse_osc_color_reply("\x1b]10;rgb:ffff/8080/0000\x07"),
            Some(Rgb::new(0xff, 0x80, 0x00))
        );
        assert_eq!(
            parse_osc_color_reply("rgb:f/8/0"),
            Some(Rgb::new(0xff, 0x88, 0x00))
        );
        assert_eq!(
            parse_osc_color_reply("rgb:12/34/56"),
            Some(Rgb::new(0x12, 0x34, 0x56))
        );
        assert_eq!(
            parse_osc_color_reply("rgb:abc/def/123"),
            Some(Rgb::new(0xab, 0xde, 0x12))
        );
        assert_eq!(parse_osc_color_reply("not-a-color"), None);
        assert_eq!(parse_osc_color_reply("rgb:12/34"), None);
        assert_eq!(parse_osc_color_reply("rgb:12/34/56/78"), None);
    }

    #[test]
    fn light_bg_and_blend() {
        assert!(!is_light_bg(Rgb::new(0x1e, 0x22, 0x2a)));
        assert!(is_light_bg(Rgb::new(0xfd, 0xf6, 0xe3)));
        assert!(!is_light_bg(Rgb::new(0, 0, 0)));
        assert!(is_light_bg(Rgb::new(255, 255, 255)));

        assert_eq!(
            blend(Rgb::new(0, 0, 0), Rgb::new(200, 100, 50), 0.5),
            Rgb::new(100, 50, 25)
        );
        assert_eq!(
            blend(Rgb::new(10, 20, 30), Rgb::new(200, 200, 200), 0.0),
            Rgb::new(10, 20, 30)
        );
        assert_eq!(
            blend(Rgb::new(10, 20, 30), Rgb::new(200, 200, 200), 1.5),
            Rgb::new(200, 200, 200)
        );
    }

    #[test]
    fn parse_kitty_graphics_ok_handles_st_bel_and_rejects_errors() {
        assert!(parse_kitty_graphics_ok("\x1b_Gi=31;OK\x1b\\"));
        assert!(parse_kitty_graphics_ok("\x1b_Gi=31;OK\x07"));
        assert!(parse_kitty_graphics_ok(
            "\x1b]4;15;rgb:eaea/eaea/eaea\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[6;16;8t\x1b[?62;22c"
        ));
        assert!(parse_kitty_graphics_ok("\x1b_Gi=31,p=1;OK\x1b\\"));

        assert!(!parse_kitty_graphics_ok("\x1b_Gi=31;EINVAL:bad\x1b\\"));
        assert!(!parse_kitty_graphics_ok("\x1b_Gi=99;OK\x1b\\"));
        assert!(!parse_kitty_graphics_ok("\x1b_Gi=31;OK"));
        assert!(!parse_kitty_graphics_ok("\x1b[?62;22c"));
    }

    #[test]
    fn parse_csi_16t_cell_size_swaps_height_and_width_to_width_height() {
        assert_eq!(parse_csi_16t_cell_size("\x1b[6;16;8t"), Some((8, 16)));
        assert_eq!(parse_csi_16t_cell_size("\x1b[6;30;16t"), Some((16, 30)));
        assert_eq!(
            parse_csi_16t_cell_size(
                "\x1b]4;15;rgb:eaea/eaea/eaea\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[6;16;8t\x1b[?62;22c"
            ),
            Some((8, 16))
        );

        assert_eq!(parse_csi_16t_cell_size("\x1b[6;0;8t"), None);
        assert_eq!(parse_csi_16t_cell_size("\x1b[6;16;0t"), None);
        assert_eq!(parse_csi_16t_cell_size("\x1b[6;16;8;1t"), None);
        assert_eq!(parse_csi_16t_cell_size("\x1b[6;16;8"), None);
        assert_eq!(parse_csi_16t_cell_size("\x1b[?62;22c"), None);
    }
}
