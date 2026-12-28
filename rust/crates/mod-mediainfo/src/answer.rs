//! Ответ ffprobe в том виде, в каком его отдаёт TorrServer: одни и те же поля есть всегда, а чего
//! ffprobe не сказал — пусто или ноль. Лишние поля ffprobe не проходят.

use serde_json::{Map, Value};

#[derive(Clone, Copy)]
enum Kind {
    Int,
    Text,
    /// Число внутри строки: `"12.5"`.
    Secs,
    /// Как есть; нет — `null`.
    Raw,
}

use Kind::*;

type Field = (&'static str, Kind);

const FORMAT: [Field; 11] = [
    ("filename", Text),
    ("nb_streams", Int),
    ("nb_programs", Int),
    ("format_name", Text),
    ("format_long_name", Text),
    ("start_time", Secs),
    ("duration", Secs),
    ("size", Text),
    ("bit_rate", Text),
    ("probe_score", Int),
    ("tags", Raw),
];

const STREAM: [Field; 21] = [
    ("index", Int),
    ("id", Text),
    ("codec_name", Text),
    ("codec_long_name", Text),
    ("codec_type", Text),
    ("codec_time_base", Text),
    ("codec_tag_string", Text),
    ("codec_tag", Text),
    ("r_frame_rate", Text),
    ("avg_frame_rate", Text),
    ("time_base", Text),
    ("start_pts", Int),
    ("start_time", Text),
    ("duration_ts", Int),
    ("duration", Text),
    ("bit_rate", Text),
    ("bits_per_raw_sample", Text),
    ("nb_frames", Text),
    ("tags", Raw),
    ("width", Int),
    ("height", Int),
];

/// Эти поля дорожки есть, только если они не пустые.
const STREAM_MORE: [Field; 17] = [
    ("field_order", Text),
    ("profile", Text),
    ("has_b_frames", Int),
    ("sample_aspect_ratio", Text),
    ("display_aspect_ratio", Text),
    ("pix_fmt", Text),
    ("level", Int),
    ("color_range", Text),
    ("color_space", Text),
    ("color_transfer", Text),
    ("color_primaries", Text),
    ("sample_fmt", Text),
    ("sample_rate", Text),
    ("channels", Int),
    ("channel_layout", Text),
    ("bits_per_sample", Int),
    ("side_data_list", Raw),
];

const DISPOSITION: [Field; 11] = [
    ("default", Int),
    ("dub", Int),
    ("original", Int),
    ("comment", Int),
    ("lyrics", Int),
    ("karaoke", Int),
    ("forced", Int),
    ("hearing_impaired", Int),
    ("visual_impaired", Int),
    ("clean_effects", Int),
    ("attached_pic", Int),
];

const CHAPTER: [Field; 5] = [("id", Int), ("time_base", Text), ("start_time", Secs), ("end_time", Secs), ("tags", Raw)];

fn one(v: &Value, kind: Kind) -> Value {
    match kind {
        Int => v.as_i64().unwrap_or(0).into(),
        Text => v.as_str().unwrap_or("").into(),
        Secs => {
            let n = v.as_str().and_then(|s| s.parse::<f64>().ok()).filter(|n| n.is_finite()).unwrap_or(0.);
            n.to_string().into()
        }
        Raw => v.clone(),
    }
}

fn pick(from: &Value, fields: &[Field]) -> Map<String, Value> {
    fields.iter().map(|(k, kind)| (k.to_string(), one(&from[*k], *kind))).collect()
}

fn stream(s: &Value) -> Value {
    let mut out = pick(s, &STREAM);
    out.insert("disposition".into(), pick(&s["disposition"], &DISPOSITION).into());
    let empty = |v: &Value| match v {
        Value::Array(l) => l.is_empty(),
        v => v.is_null() || *v == 0 || *v == "",
    };
    out.extend(pick(s, &STREAM_MORE).into_iter().filter(|(_, v)| !empty(v)));
    out.into()
}

/// `name` — что написать вместо имени файла, которое видел ffprobe.
pub fn shape(out: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let v: Value = serde_json::from_slice(out).map_err(|e| format!("error parsing ffprobe output: {e}"))?;
    if !v["format"].is_object() {
        return Err("no format data found in ffprobe output".into());
    }
    let mut format = pick(&v["format"], &FORMAT);
    format.insert("filename".into(), name.into());
    let list = |k: &str, one: &dyn Fn(&Value) -> Value| v[k].as_array().map_or(Value::Null, |l| l.iter().map(one).collect());
    let all = serde_json::json!({
        "streams": list("streams", &stream),
        "format": format,
        "chapters": list("chapters", &|c| pick(c, &CHAPTER).into()),
    });
    serde_json::to_vec(&all).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_torrserver() {
        let out = r#"{"streams": [{"index": 1, "id": "0x2", "codec_type": "audio", "channels": 6, "width": "x", "level": 0, "новое": 1,
            "disposition": {"default": 1, "captions": 1}, "tags": {"language": "rus"}, "side_data_list": []}],
            "chapters": [{"id": 5, "start": 0, "start_time": "0.000000", "end_time": "61.500000", "tags": {"title": "Глава"}}],
            "format": {"filename": "http://127.1.2.3:5/секрет", "duration": "5400.120000", "size": "7", "nb_stream_groups": 0}}"#;
        let v: Value = serde_json::from_slice(&shape(out.as_bytes(), "имя").unwrap()).unwrap();
        let s = &v["streams"][0];
        assert_eq!((&s["channels"], &s["width"], &s["id"], &s["codec_name"]), (&6.into(), &0.into(), &"0x2".into(), &"".into()));
        assert_eq!((&s["disposition"]["default"], &s["disposition"]["dub"], &s["tags"]["language"]), (&1.into(), &0.into(), &"rus".into()));
        for gone in ["level", "profile", "side_data_list", "новое"] {
            assert!(s.get(gone).is_none(), "{gone}");
        }
        assert!(s["disposition"].get("captions").is_none());
        let (f, c) = (&v["format"], &v["chapters"][0]);
        assert_eq!(
            (&f["filename"], &f["duration"], &f["start_time"], &f["tags"]),
            (&"имя".into(), &"5400.12".into(), &"0".into(), &Value::Null)
        );
        assert_eq!(
            (&c["id"], &c["start_time"], &c["end_time"], &c["tags"]["title"]),
            (&5.into(), &"0".into(), &"61.5".into(), &"Глава".into())
        );
        let v: Value = serde_json::from_slice(&shape(br#"{"format": {}}"#, "").unwrap()).unwrap();
        assert!(v["streams"].is_null() && v["chapters"].is_null());
        for bad in ["", "{", "{}", "[]", r#"{"format": 1}"#] {
            assert!(shape(bad.as_bytes(), "").is_err(), "{bad}");
        }
    }
}
