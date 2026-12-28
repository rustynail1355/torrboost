//! `/ffp` — сведения о дорожках файла; их узнаёт модуль mediainfo.

use crate::bot::{Done, Talk};
use crate::text::{cut, escape, fill, size};
use serde_json::Value;
use std::fmt::Write;

/// Сообщение не длиннее 4096 знаков; разметку Telegram не считает, и `&amp;` для него один знак.
const LONG: usize = 3800;
const WORD: usize = 120;

pub fn command(t: &Talk, args: &[&str]) -> Done {
    let [which, n, rest @ ..] = args else { return t.send(t.tr("ffp_usage")) };
    let Some(hash) = t.resolve(which) else { return t.send(t.tr("invalid_hash")) };
    let Some(n) = n.parse::<usize>().ok().filter(|n| *n > 0) else { return t.send(t.tr("ffp_file_index")) };
    if t.known(hash).is_none() {
        return t.lost(hash);
    }
    match t.bot.ask("GET", &format!("/ffp/{hash}/{n}"), &[], &mut || t.bot.api.stopped()) {
        Err(e) if e == "status 404" => t.send(t.tr("ffp_off")),
        Err(e) => t.send(&fill(t.tr("ffp_error"), &[&escape(&t.bot.api.plain(&e))])),
        Ok(v) if rest.last().is_some_and(|a| ["json", "--json", "-j"].contains(&&*a.to_lowercase())) => {
            let raw = serde_json::to_string_pretty(&v).unwrap_or_default();
            t.send(&format!("<pre>{}</pre>", fit(raw.lines())))
        }
        Ok(v) => t.send(&human(t, &v)),
    }
}

/// Строки целиком, сколько помещается. Кавычки не заменяем: вне ссылок Telegram этого не просит, а в json
/// их сотни.
fn fit<'s>(lines: impl Iterator<Item = &'s str>) -> String {
    let (mut s, mut used) = (String::new(), 0);
    for l in lines {
        let l = cut(l, WORD * 4);
        used += crate::text::length(&l) + 1;
        if used > LONG {
            return s + "...";
        }
        s += &l.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        s.push('\n');
    }
    s
}

/// Поле словом: ffprobe пишет числа то числами, то строками.
fn word(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(escape(&cut(s, WORD))),
        Value::Number(n) if n.as_f64() != Some(0.) => Some(n.to_string()),
        _ => None,
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok()).filter(|n| *n > 0.)
}

/// Метка `title` или с языком: `title-rus`.
fn tag(s: &Value, name: &str) -> Option<String> {
    let tags = s["tags"].as_object()?;
    let long = || tags.iter().find(|(k, _)| k.strip_prefix(name).is_some_and(|r| r.starts_with('-'))).map(|(_, v)| v);
    word(tags.get(name).or_else(long)?)
}

fn human(t: &Talk, v: &Value) -> String {
    let rate = |v: &Value| number(v).map(|n| format!("{}/s", size(n as u64)));
    let mut parts = vec![];
    let f = &v["format"];
    if f.is_object() {
        let mut s = format!("<b>📁 {}</b>", t.tr("ffp_format"));
        let time = number(&f["duration"]).map(|d| d as u64).filter(|d| *d > 0);
        let rows = [
            ("ffp_container", word(&f["format_long_name"])),
            ("ffp_duration", time.map(|d| format!("{:02}:{:02}:{:02}", d / 3600, d / 60 % 60, d % 60))),
            ("ffp_size", number(&f["size"]).map(|n| size(n as u64))),
            ("ffp_bitrate", rate(&f["bit_rate"])),
        ];
        put(t, &mut s, rows);
        parts.push(s);
    }
    parts.push(format!("<b>🎬 {}</b>", t.tr("ffp_streams")));
    for (i, s) in v["streams"].as_array().into_iter().flatten().enumerate() {
        let with = |v: Option<String>, more: Option<String>| v.map(|v| more.map_or(v.clone(), |m| format!("{v} ({m})")));
        let codec = |more| with(word(&s["codec_long_name"]).or_else(|| word(&s["codec_name"])), more);
        let (codec, title) = (|p: bool| codec(if p { word(&s["profile"]) } else { None }), tag(s, "title"));
        let lang = tag(s, "language").map_or(String::new(), |l| format!(" [{l}]"));
        let head = |name: &str| format!("<b>#{i} {name}</b>{lang}");
        let mut row;
        match s["codec_type"].as_str().unwrap_or_default() {
            "video" => {
                row = head(t.tr("ffp_video"));
                let frame = number(&s["width"]).zip(number(&s["height"])).map(|(w, h)| format!("{w}×{h}"));
                let shape = word(&s["display_aspect_ratio"]).filter(|r| r != "0:0");
                let color = ["color_space", "color_transfer", "color_primaries"].map(|k| word(&s[k]).unwrap_or("—".into()));
                let known = color.iter().take(2).any(|c| c != "—");
                let rows = [
                    ("ffp_codec", codec(true)),
                    ("ffp_resolution", with(frame, shape)),
                    ("ffp_pixel", word(&s["pix_fmt"])),
                    ("ffp_fps", word(&s["r_frame_rate"]).filter(|r| r != "0/0")),
                    ("ffp_bitrate", rate(&s["bit_rate"])),
                    ("ffp_color", known.then(|| color.join(" / "))),
                    ("ffp_title", title),
                ];
                put(t, &mut row, rows);
            }
            "audio" => {
                row = head(t.tr("ffp_audio"));
                let channels = word(&s["channel_layout"]).or_else(|| word(&s["channels"]).map(|n| format!("{n} ch")));
                let rows = [
                    ("ffp_codec", codec(true)),
                    ("ffp_samplerate", word(&s["sample_rate"]).map(|r| format!("{r} Hz"))),
                    ("ffp_channels", channels),
                    ("ffp_bitrate", rate(&s["bit_rate"])),
                    ("ffp_title", title),
                ];
                put(t, &mut row, rows);
            }
            "subtitle" => {
                row = head(t.tr("ffp_subtitle"));
                put(t, &mut row, [("ffp_codec", codec(false)), ("ffp_title", title)]);
            }
            other => {
                row = head(&escape(&cut(other, WORD)));
                put(t, &mut row, [("ffp_codec", codec(false))]);
            }
        }
        // Дорожку показываем целиком или никак: разметка, обрезанная посередине, не дойдёт вовсе.
        if parts.iter().map(|p| crate::text::length(p) + 2).sum::<usize>() + crate::text::length(&row) > LONG {
            parts.push("...".into());
            break;
        }
        parts.push(row);
    }
    parts.join("\n\n")
}

fn put<const N: usize>(t: &Talk, s: &mut String, rows: [(&'static str, Option<String>); N]) {
    for (name, v) in rows {
        if let Some(v) = v {
            let _ = write!(s, "\n  {}: {v}", t.tr(name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn words_of_ffprobe() {
        assert_eq!(
            (word(&json!("<a>")), word(&json!(48000)), word(&json!(0)), word(&json!(""))),
            (Some("&lt;a&gt;".into()), Some("48000".into()), None, None)
        );
        assert_eq!((number(&json!("12.5")), number(&json!(3)), number(&json!("N/A"))), (Some(12.5), Some(3.), None));
        let s = json!({ "tags": { "title-rus": "Б", "titles": "x", "language": "rus" } });
        assert_eq!((tag(&s, "title"), tag(&s, "language"), tag(&json!({}), "title")), (Some("Б".into()), Some("rus".into()), None));
    }

    #[test]
    fn long_answer_is_cut_by_lines() {
        assert_eq!(fit("a\n<b>".lines()), "a\n&lt;b&gt;\n");
        let s = fit(std::iter::repeat_n("<&><&><&>", 1000));
        assert!(s.ends_with(";\n...") && s.lines().count() == LONG / 10 + 1, "{}", s.lines().count());
        // Описание дорожек обычного mp4 помещается целиком.
        let json = "      \"codec_name\": \"aac\",\n".repeat(130);
        assert_eq!(fit(json.lines()), json);
    }
}
