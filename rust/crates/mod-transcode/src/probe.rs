//! Что в файле: ответ ffprobe в том виде, в каком его отдаёт `/gst/<хеш>/probe` у TorrServer. Там это
//! вывод gst-discoverer, поэтому `Codec` здесь похож на его строку, но короче.

use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Probe {
    #[serde(rename = "DurationNS")]
    pub duration: u64,
    pub file_size: u64,
    pub container: String,
    pub container_caps_name: &'static str,
    pub tracks: Vec<Track>,
    /// Сколько байт и наносекунд в одном куске звука, если все они одинаковы. Скорости из заголовка верить нельзя: в DTS
    /// там 1536 Кбит/с, а на деле 1510, и за час набежала бы минута.
    #[serde(skip)]
    pub pace: Option<(u64, u64)>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Track {
    /// Среди дорожек своего вида, с нуля.
    pub index: usize,
    pub pad_name: String,
    #[serde(rename = "Type")]
    pub kind: &'static str,
    pub codec: String,
    pub caps_name: &'static str,
    pub title: String,
    pub language: String,
    pub width: u32,
    pub height: u32,
    pub channels: u32,
    pub rate: u32,
    pub frame_rate_num: u32,
    pub frame_rate_den: u32,
    pub colorimetry: String,
    pub transfer: String,
    pub primaries: String,
    pub matrix: String,
    pub bit_depth: u32,
    pub has_mastering_display_info: bool,
    pub has_content_light_level: bool,
    pub is_dolby_vision: bool,
    pub dolby_vision_profile: u32,
    /// pq, hlg или пусто.
    pub video_transfer: &'static str,
    /// Номер дорожки в файле: его понимает `-map`.
    #[serde(skip)]
    pub stream: usize,
    /// Имя у ffprobe.
    #[serde(skip)]
    pub name: String,
    #[serde(skip)]
    pub profile: String,
}

impl Track {
    pub fn is_hdr(&self) -> bool {
        self.is_dolby_vision || !self.video_transfer.is_empty()
    }

    /// AAC, который браузеры играют как есть: LC и HE. Main, SSR и LTP они не понимают.
    pub fn is_browser_aac(&self) -> bool {
        self.name == "aac" && !["Main", "SSR", "LTP"].contains(&self.profile.as_str())
    }

    /// Субтитры-текст; картинки (PGS, VobSub) в WebVTT не перевести.
    pub fn is_text(&self) -> bool {
        self.kind == "subtitle" && ["subrip", "ass", "ssa", "webvtt", "mov_text", "text"].contains(&self.name.as_str())
    }
}

/// Эти форматы ffmpeg можно открывать. Без списка он принял бы за фильм и плейлист со ссылками на чужие адреса.
pub const FORMATS: &str = "matroska,avi,mov,mpegts";
/// То же для озвучек отдельными файлами: форматы тех расширений, которые находит модуль `subtitles`.
pub const VOICES: &str = "matroska,mov,aac,ac3,eac3,dts,flac,mp3,ogg,truehd,wav";

/// Двое суток.
const LONGEST: u64 = 48 * 3600 * 1_000_000_000;
/// У сериалов с десятками озвучек и шрифтов бывает больше сотни.
const TRACKS: usize = 512;

impl Probe {
    pub fn video(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == "video")
    }

    /// Дорожка звука с этим номером, а если такой нет — первая.
    pub fn audio(&self, index: i64) -> Option<&Track> {
        let mut all = self.tracks.iter().filter(|t| t.kind == "audio");
        all.clone().find(|t| i64::try_from(t.index) == Ok(index)).or_else(|| all.next())
    }

    pub fn is_matroska(&self) -> bool {
        ["video/x-matroska", "video/webm"].contains(&self.container_caps_name)
    }

    pub fn is_avi(&self) -> bool {
        self.container_caps_name == "video/x-msvideo"
    }

    pub fn read(out: &[u8], file_size: u64) -> Result<Probe, String> {
        let v: Value = serde_json::from_slice(out).map_err(|_| "ffprobe returned no stream info")?;
        let format = v["format"]["format_name"].as_str().unwrap_or("");
        let doc = v["format"]["tags"].as_object().and_then(|t| t.iter().find(|(k, _)| k.eq_ignore_ascii_case("doctype")));
        let webm = doc.is_some_and(|(_, v)| v == "webm");
        let (container, caps) = match format.split(',').next().unwrap_or("") {
            "matroska" if webm => ("WebM", "video/webm"),
            "matroska" => ("Matroska", "video/x-matroska"),
            "avi" => ("AVI", "video/x-msvideo"),
            "mov" => ("Quicktime", "video/quicktime"),
            "mpegts" => ("MPEG-2 Transport Stream", "video/mpegts"),
            _ => (format, ""),
        };
        // Длину пишет автор файла: по ней строятся списки кусков. Невероятную считаем неизвестной.
        let duration = v["format"]["duration"].as_str().and_then(nanos).filter(|d| *d <= LONGEST).unwrap_or(0);
        let mut p = Probe { duration, file_size, container: container.into(), container_caps_name: caps, tracks: vec![], pace: pace(&v) };
        for s in v["streams"].as_array().into_iter().flatten().take(TRACKS) {
            if let Some(mut t) = track(s) {
                t.index = p.tracks.iter().filter(|x| x.kind == t.kind).count();
                t.pad_name = format!("{}_{}", t.kind, t.index);
                p.tracks.push(t);
            }
        }
        Ok(p)
    }
}

/// По началу файла: ffprobe показывает его куски, если попросить.
fn pace(v: &Value) -> Option<(u64, u64)> {
    let rate: u64 = v["streams"][0]["sample_rate"].as_str()?.parse().ok().filter(|r| (8000..=192_000).contains(r))?;
    let all = v["packets"].as_array().filter(|a| a.len() >= 8)?;
    let one = |p: &Value| Some((p["size"].as_str()?.parse::<u64>().ok()?, nanos(p["duration_time"].as_str()?)?));
    let (size, time) = one(&all[0]).filter(|(s, t)| (1..1 << 20).contains(s) && (1..1_000_000_000).contains(t))?;
    let same = |p| one(p).is_some_and(|(s, t)| s == size && t == time);
    // Время в ответе округлено, а число отсчётов — целое.
    let samples = ((time * rate + 500_000_000) / 1_000_000_000).max(1);
    all.iter().all(same).then_some((size, samples * 1_000_000_000 / rate))
}

/// `"5400.120000"` → наносекунды, без потери последних знаков.
pub fn nanos(s: &str) -> Option<u64> {
    let (a, b) = s.split_once('.').unwrap_or((s, ""));
    let b: String = b.chars().chain("000000000".chars()).take(9).collect();
    a.parse::<u64>().ok()?.checked_mul(1_000_000_000)?.checked_add(b.parse().ok()?)
}

fn track(s: &Value) -> Option<Track> {
    let text = |k: &str| s[k].as_str().unwrap_or("").to_string();
    let int = |k: &str| s[k].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    let tag = |k: &str| {
        let tags = s["tags"].as_object()?;
        tags.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).and_then(|(_, v)| v.as_str()).map(str::to_string)
    };
    // Обложка — тоже «видео».
    let kind = match s["codec_type"].as_str()? {
        "video" if s["disposition"]["attached_pic"] != 1 => "video",
        "audio" => "audio",
        "subtitle" => "subtitle",
        _ => return None,
    };
    let name = text("codec_name");
    let mut t = Track {
        kind,
        caps_name: caps(kind, &name),
        title: tag("title").unwrap_or_default(),
        language: language(&tag("language").unwrap_or_default()),
        stream: s["index"].as_u64()? as usize,
        profile: text("profile"),
        ..Track::default()
    };
    let low = |s: &str| s.to_lowercase().replace(' ', "-");
    match kind {
        "video" => {
            (t.width, t.height) = (int("width"), int("height"));
            let rate = |k: &str| {
                let (n, d) = s[k].as_str()?.split_once('/')?;
                Some((n.parse::<u32>().ok()?, d.parse::<u32>().ok()?)).filter(|(n, d)| *n > 0 && *d > 0 && n / d < 1000)
            };
            (t.frame_rate_num, t.frame_rate_den) = rate("avg_frame_rate").or_else(|| rate("r_frame_rate")).unwrap_or((0, 0));
            let pix = text("pix_fmt");
            t.bit_depth = if pix.contains("10") {
                10
            } else if pix.contains("12") {
                12
            } else if pix.is_empty() {
                0
            } else {
                8
            };
            (t.transfer, t.primaries, t.matrix) = (text("color_transfer"), text("color_primaries"), text("color_space"));
            t.video_transfer = match t.transfer.as_str() {
                "smpte2084" => "pq",
                "arib-std-b67" => "hlg",
                _ => "",
            };
            t.colorimetry = match (t.video_transfer, t.matrix.as_str()) {
                ("", m) => m.into(),
                (h, _) => format!("bt2100-{h}"),
            };
            for d in s["side_data_list"].as_array().into_iter().flatten() {
                let what = d["side_data_type"].as_str().unwrap_or("");
                t.has_mastering_display_info |= what.starts_with("Mastering display");
                t.has_content_light_level |= what.starts_with("Content light level");
                if what.starts_with("DOVI") {
                    t.is_dolby_vision = true;
                    t.dolby_vision_profile = d["dv_profile"].as_u64().unwrap_or(0) as u32;
                }
            }
            t.codec = format!(
                "{}, profile=(string){}, width=(int){}, height=(int){}, framerate=(fraction){}/{}, bit-depth-luma=(uint){}",
                if t.caps_name.is_empty() { &name } else { t.caps_name },
                low(&t.profile),
                t.width,
                t.height,
                t.frame_rate_num,
                t.frame_rate_den.max(1),
                t.bit_depth
            );
        }
        "audio" => {
            t.channels = int("channels");
            t.rate = s["sample_rate"].as_str().and_then(|r| r.parse().ok()).unwrap_or(0);
            let head = match name.as_str() {
                "aac" => format!("audio/mpeg, mpegversion=(int)4, profile=(string){}", low(&t.profile)),
                _ if t.caps_name.is_empty() => format!("audio/x-{name}"),
                _ => t.caps_name.into(),
            };
            t.codec = format!("{head}, rate=(int){}, channels=(int){}", t.rate, t.channels);
        }
        _ => {
            t.codec = match name.as_str() {
                "subrip" | "webvtt" | "mov_text" => "text",
                "hdmv_pgs_subtitle" => "pgs",
                "dvd_subtitle" => "dvd",
                n => n,
            }
            .into();
        }
    }
    t.name = name;
    Some(t)
}

fn caps(kind: &str, name: &str) -> &'static str {
    match (kind, name) {
        ("video", "h264") => "video/x-h264",
        ("video", "hevc") => "video/x-h265",
        ("video", "av1") => "video/x-av1",
        ("video", "vp9") => "video/x-vp9",
        ("video", "vp8") => "video/x-vp8",
        ("audio", "eac3") => "audio/x-eac3",
        ("audio", "ac3") => "audio/x-ac3",
        ("audio", "aac" | "mp3" | "mp2") => "audio/mpeg",
        ("audio", "opus") => "audio/x-opus",
        ("audio", "vorbis") => "audio/x-vorbis",
        ("audio", "flac") => "audio/x-flac",
        ("subtitle", "subrip" | "webvtt" | "mov_text" | "text") => "text/x-raw",
        ("subtitle", "ass") => "application/x-ass",
        ("subtitle", "ssa") => "application/x-ssa",
        ("subtitle", "hdmv_pgs_subtitle") => "subpicture/x-pgs",
        ("subtitle", "dvd_subtitle") => "subpicture/x-dvd",
        ("subtitle", _) => "application/x-subtitle-unknown",
        _ => "",
    }
}

/// В mkv язык — три буквы, а браузеру и приложениям TorrServer отдаёт две.
fn language(s: &str) -> String {
    const ALL: &str = "rus:ru eng:en ukr:uk bel:be kaz:kk jpn:ja kor:ko chi:zh zho:zh ger:de deu:de fre:fr fra:fr spa:es ita:it por:pt pol:pl \
        cze:cs ces:cs slo:sk slk:sk hun:hu rum:ro ron:ro bul:bg srp:sr hrv:hr slv:sl mac:mk mkd:mk gre:el ell:el tur:tr ara:ar heb:he per:fa \
        fas:fa hin:hi tam:ta tel:te tha:th vie:vi ind:id may:ms msa:ms dut:nl nld:nl swe:sv nor:no nob:nb dan:da fin:fi ice:is isl:is est:et \
        lav:lv lit:lt geo:ka kat:ka arm:hy hye:hy aze:az uzb:uz tgk:tg kir:ky mon:mn lat:la cat:ca baq:eu eus:eu glg:gl gle:ga wel:cy cym:cy \
        alb:sq sqi:sq bos:bs ben:bn urd:ur fil:fil";
    let low = s.trim().to_ascii_lowercase();
    match ALL.split_whitespace().filter_map(|p| p.split_once(':')).find(|(long, _)| *long == low) {
        Some((_, short)) => short.into(),
        None if low.is_empty() => "und".into(),
        None => low.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(16).collect(),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const FILM: &str = r#"{"streams":[
        {"index":0,"codec_name":"mjpeg","codec_type":"video","disposition":{"attached_pic":1}},
        {"index":1,"codec_name":"hevc","codec_type":"video","profile":"Main 10","width":3840,"height":2160,"pix_fmt":"yuv420p10le",
         "avg_frame_rate":"24000/1001","color_transfer":"smpte2084","color_primaries":"bt2020","color_space":"bt2020nc",
         "side_data_list":[{"side_data_type":"DOVI configuration record","dv_profile":8},{"side_data_type":"Mastering display metadata"}]},
        {"index":2,"codec_name":"dts","codec_type":"audio","sample_rate":"48000","channels":6,"tags":{"LANGUAGE":"rus","title":"Дубляж"}},
        {"index":3,"codec_name":"aac","codec_type":"audio","profile":"LC","sample_rate":"44100","channels":2,"tags":{"language":"eng"}},
        {"index":4,"codec_name":"subrip","codec_type":"subtitle","tags":{"language":"rus","title":"Полные \"1\""}},
        {"index":5,"codec_name":"hdmv_pgs_subtitle","codec_type":"subtitle"},
        {"index":6,"codec_name":"ass","codec_type":"subtitle"},
        {"index":7,"codec_name":"ttf","codec_type":"attachment"}],
        "format":{"format_name":"matroska,webm","duration":"5400.123000"}}"#;

    #[test]
    fn reads_film() {
        let p = Probe::read(FILM.as_bytes(), 7).unwrap();
        assert_eq!((p.duration, p.file_size, p.container.as_str(), p.is_matroska()), (5_400_123_000_000, 7, "Matroska", true));
        let v = p.video().unwrap();
        assert_eq!((v.stream, v.index, v.caps_name, v.bit_depth, v.video_transfer), (1, 0, "video/x-h265", 10, "pq"));
        assert!(v.is_hdr() && v.dolby_vision_profile == 8 && v.has_mastering_display_info);
        let a = |n| p.audio(n).unwrap();
        assert_eq!((a(0).stream, a(1).stream, a(9).stream, a(-1).stream), (2, 3, 2, 2));
        assert_eq!(
            (a(0).language.as_str(), a(0).title.as_str(), a(0).is_browser_aac(), a(1).is_browser_aac()),
            ("ru", "Дубляж", false, true)
        );
        let subs: Vec<_> = p.tracks.iter().filter(|t| t.kind == "subtitle").map(|t| (t.index, t.is_text(), t.language.as_str())).collect();
        assert_eq!(subs, [(0, true, "ru"), (1, false, "und"), (2, true, "und")]);
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["Tracks"][0].as_object().unwrap().len(), 23);
        assert!(
            v["Tracks"][0]["IsDolbyVision"] == true && v["Tracks"][0]["FrameRateNum"] == 24000 && v["DurationNS"] == 5_400_123_000_000u64
        );
        let long = FILM.replace("5400.123000", "10000000000");
        assert_eq!(Probe::read(long.as_bytes(), 7).unwrap().duration, 0);
        for bad in ["", "{", "[]", "{}"] {
            assert!(Probe::read(bad.as_bytes(), 0).map_or(true, |p| p.video().is_none()), "{bad}");
        }
    }

    #[test]
    fn exact_time() {
        assert_eq!((nanos("24.023000"), nanos("7"), nanos("0.1234567899")), (Some(24_023_000_000), Some(7_000_000_000), Some(123_456_789)));
        assert!(nanos("-1").is_none() && nanos("99999999999999").is_none() && nanos("N/A").is_none());
    }
}
