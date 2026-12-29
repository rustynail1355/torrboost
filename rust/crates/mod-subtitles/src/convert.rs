//! Субтитры srt, ass, ssa и vtt — в WebVTT; кодировки UTF-8 и Windows-1251.

/// `None` — разобрать нечего. Из ass остаётся только текст: цвета, места и шрифты пропадают.
pub fn to_vtt(raw: Vec<u8>, format: &str) -> Option<String> {
    let mut text = lines(decode(raw));
    match format {
        "vtt" if text.starts_with("WEBVTT") => Some(text),
        "vtt" | "srt" => {
            if format == "srt" {
                text = srt_times(text);
            }
            text.insert_str(0, "WEBVTT\n\n");
            Some(text)
        }
        "ass" | "ssa" => ass(&text),
        _ => None,
    }
}

/// Концы строк — `\n`. На месте: файл бывает в 16 МБ, лишние копии ни к чему.
fn lines(text: String) -> String {
    let mut b = text.into_bytes();
    let mut was = 0;
    b.retain_mut(|c| {
        let extra = *c == b'\n' && was == b'\r';
        was = *c;
        if *c == b'\r' {
            *c = b'\n';
        }
        !extra
    });
    String::from_utf8(b).expect("менялись только концы строк")
}

/// `00:00:01,000` → `00:00:01.000`.
fn srt_times(text: String) -> String {
    const LIKE: &[u8; 12] = b"00:00:00,000";
    let mut b = text.into_bytes();
    let mut i = 0;
    while i + LIKE.len() <= b.len() {
        let here = LIKE.iter().zip(&b[i..]).all(|(l, c)| if *l == b'0' { c.is_ascii_digit() } else { l == c });
        if here {
            b[i + 8] = b'.';
        }
        i += if here { LIKE.len() } else { 1 };
    }
    String::from_utf8(b).expect("менялись только запятые")
}

struct Cue {
    start: i64, // миллисекунды
    end: i64,
    text: String,
}

fn ass(text: &str) -> Option<String> {
    let mut events = false;
    // Сколько полей в строке и какие из них начало, конец и текст.
    let mut format: Option<(usize, usize, usize, usize)> = None;
    let mut cues = vec![];
    for line in text.split('\n').map(str::trim) {
        if line.starts_with('[') {
            events = line.eq_ignore_ascii_case("[Events]");
        } else if !events {
        } else if let Some(l) = line.strip_prefix("Format:") {
            let names: Vec<String> = l.split(',').map(|f| f.trim().to_lowercase()).collect();
            let find = |n: &str| names.iter().rposition(|f| f == n);
            format = find("start").zip(find("end")).zip(find("text")).map(|((s, e), t)| (names.len(), s, e, t));
        } else if let (Some(l), Some((n, s, e, t))) = (line.strip_prefix("Dialogue:"), format) {
            // Текст — последнее поле, запятые в нём бывают.
            let parts: Vec<&str> = l.splitn(n, ',').collect();
            if parts.len() < n {
                continue;
            }
            let (Some(start), Some(end)) = (ass_time(parts[s]), ass_time(parts[e])) else { continue };
            let text = ass_text(parts[t]);
            if end > start && !text.is_empty() {
                cues.push(Cue { start, end, text });
            }
        }
    }
    if cues.is_empty() {
        return None;
    }
    cues.sort_by_key(|c| c.start);
    let mut out = String::from("WEBVTT\n\n");
    for c in cues {
        out += &format!("{} --> {}\n{}\n\n", vtt_time(c.start), vtt_time(c.end), c.text);
    }
    Some(out)
}

/// `0:01:23.45` → миллисекунды. Что идёт дальше, не важно.
fn ass_time(s: &str) -> Option<i64> {
    let mut rest = s.trim();
    let mut n = [0i64; 4];
    for (i, x) in n.iter_mut().enumerate() {
        if i > 0 {
            rest = rest.strip_prefix(if i == 3 { '.' } else { ':' })?;
        }
        rest = rest.trim_start();
        let digits = rest.strip_prefix(['+', '-']).unwrap_or(rest);
        let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len()) + rest.len() - digits.len();
        *x = rest[..end].parse().ok()?;
        rest = &rest[end..];
    }
    let [h, m, s, c] = n;
    let sec = h.checked_mul(60)?.checked_add(m)?.checked_mul(60)?.checked_add(s)?;
    sec.checked_mul(1000)?.checked_add(c.checked_mul(10)?)
}

fn vtt_time(ms: i64) -> String {
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

fn ass_text(s: &str) -> String {
    if s.contains("\\p1") {
        return String::new(); // рисунок, а не текст
    }
    let mut bare = String::new();
    let mut rest = s;
    while let Some((a, b)) = rest.split_once('{') {
        // Скобка без пары — часть текста.
        let Some((_, after)) = b.split_once('}') else { break };
        bare += a;
        rest = after;
    }
    bare += rest;
    let mut s = bare.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    s = s.replace("\\N", "\n").replace("\\n", "\n").replace("\\h", " ");
    while s.contains("\n\n") {
        s = s.replace("\n\n", "\n"); // пустая строка закончила бы реплику
    }
    s.trim().to_string()
}

/// Байты файла → текст. Не UTF-8 — значит, Windows-1251: русские субтитры часто в ней.
pub fn decode(mut b: Vec<u8>) -> String {
    if b.starts_with(b"\xef\xbb\xbf") {
        b.drain(..3);
    }
    let b = match String::from_utf8(b) {
        Ok(s) => return s,
        Err(e) => e.into_bytes(),
    };
    // Почти весь текст в UTF-8, испорчено несколько байт: это не Windows-1251.
    let (mut good, mut bad) = (0, 0);
    for c in b.utf8_chunks() {
        good += c.valid().bytes().filter(|b| *b >= 0x80).count();
        bad += c.invalid().len();
    }
    if good == 0 || bad * 10 > good {
        return b.iter().map(|c| from_1251(*c)).collect();
    }
    let (mut out, mut gap) = (String::new(), false);
    for c in b.utf8_chunks() {
        out += c.valid();
        // Испорченные байты подряд — один знак замены.
        gap = gap && c.valid().is_empty();
        if !c.invalid().is_empty() && !gap {
            out.push('\u{fffd}');
            gap = true;
        }
    }
    out
}

/// Байты 0x80…0xBF в Windows-1251; байт 0x98 не занят.
const HIGH: [char; 64] = [
    'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ', //
    'ђ', '‘', '’', '“', '”', '•', '–', '—', '\u{fffd}', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ', //
    '\u{a0}', 'Ў', 'ў', 'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬', '\u{ad}', '®', 'Ї', //
    '°', '±', 'І', 'і', 'ґ', 'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
];

fn from_1251(c: u8) -> char {
    match c {
        0..0x80 => c as char,
        0x80..0xc0 => HIGH[c as usize - 0x80],
        _ => char::from_u32(c as u32 - 0xc0 + 'А' as u32).unwrap_or('?'),
    }
}

fn to_1251(c: char) -> u8 {
    match c {
        '\0'..='\x7f' => c as u8,
        'А'..='я' => (c as u32 - 'А' as u32 + 0xc0) as u8,
        '\u{fffd}' => b'?',
        _ => HIGH.iter().position(|h| *h == c).map_or(b'?', |i| i as u8 + 0x80),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Charset {
    Utf8,
    Windows1251,
}

impl Charset {
    pub fn named(s: &str) -> Option<Charset> {
        match s.trim().replace('_', "-").to_lowercase().as_str() {
            "" | "utf8" | "utf-8" => Some(Charset::Utf8),
            "windows-1251" | "cp1251" | "win1251" | "1251" => Some(Charset::Windows1251),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Charset::Utf8 => "utf-8",
            Charset::Windows1251 => "windows-1251",
        }
    }

    /// Знаки, которых в кодировке нет, становятся `?`.
    pub fn encode(self, s: String) -> Vec<u8> {
        match self {
            Charset::Utf8 => s.into_bytes(),
            Charset::Windows1251 => s.chars().map(to_1251).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_and_vtt() {
        let srt = b"1\r\n00:00:01,000 --> 00:00:02,500\r\nHello, 1,000\r\n";
        assert_eq!(to_vtt(srt.to_vec(), "srt").unwrap(), "WEBVTT\n\n1\n00:00:01.000 --> 00:00:02.500\nHello, 1,000\n");
        assert_eq!(to_vtt(b"\xef\xbb\xbfWEBVTT\r\rx\r\n\r\n\n".to_vec(), "vtt").unwrap(), "WEBVTT\n\nx\n\n\n");
        assert_eq!(to_vtt(b"x".to_vec(), "vtt").unwrap(), "WEBVTT\n\nx");
        assert!(to_vtt(b"x".to_vec(), "sub").is_none());
    }

    #[test]
    fn ass_to_vtt() {
        let head = "[Script Info]\nTitle: x\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
        let one = |s: &str| to_vtt(format!("{head}{s}\n").into_bytes(), "ass");
        assert_eq!(
            one("Dialogue: 0,0:00:03.00,0:00:04.50,D,,0,0,0,,{\\i1}Hello, <b>{\\i0}\\N\\Nsecond {x\nDialogue: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,first\nComment: 0,0:00:03.00,0:00:04.00,D,,0,0,0,,skip").unwrap(),
            "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nfirst\n\n00:00:03.000 --> 00:00:04.500\nHello, &lt;b&gt;\nsecond {x\n\n"
        );
        for no in [
            "Dialogue: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,{\\p1}m 0 0",
            "Dialogue: 0,0:00:02.00,0:00:02.00,D,,0,0,0,,x",
            "Dialogue: 0,0:00:02.00,99999999999999999999:00:02.00,D,,0,0,0,,x",
            "Dialogue: 0,0:00:02.00,9223372036854775807:00:02.00,D,,0,0,0,,x",
            "Dialogue: 0,0:00:01.00",
            "",
        ] {
            assert!(one(no).is_none(), "{no}");
        }
        // Вторая строка Format короче первой: у TorrServer здесь было падение.
        assert!(
            to_vtt(b"[Events]\nFormat: A, Start, End, Text\nFormat: Start, End\nDialogue: 0:00:01.00,0:00:02.00\n".to_vec(), "ass")
                .is_none()
        );
    }

    #[test]
    fn charsets() {
        let cp = [0xaf, 0xe6, 0xe0, 0xea, 0x20, 0xb3, 0x20, 0xba, 0xed, 0xee, 0xf2, 0x2c, 0x20, 0xb4, 0xe0, 0xed, 0xee, 0xea];
        assert_eq!(decode(cp.to_vec()), "Їжак і єнот, ґанок");
        assert_eq!(Charset::named(" CP1251").unwrap().encode("Їжак і єнот, ґанок".into()), cp);
        assert_eq!(Charset::Windows1251.encode("a→b\u{fffd}ёЁя".into()), b"a?b?\xb8\xa8\xff");
        // Все байты туда и обратно; незанятый 0x98 — знак замены.
        for c in (0..=255u8).filter(|c| *c != 0x98) {
            assert_eq!(to_1251(from_1251(c)), c);
        }
        assert_eq!(decode("Привет, мир".into()), "Привет, мир");
        assert_eq!(
            decode([&b"\xff\xff"[..], "Привет, мир и всем привет".as_bytes(), b"\xd0"].concat()),
            "\u{fffd}Привет, мир и всем привет\u{fffd}"
        );
        assert!(Charset::named("koi8-r").is_none() && Charset::named("UTF_8") == Some(Charset::Utf8));
    }
}
