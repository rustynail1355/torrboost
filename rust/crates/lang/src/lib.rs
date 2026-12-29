//! Все тексты для человека: по файлу на язык в `rust/lang`. Новый язык — новый файл, код не меняется. Чего в
//! переводе нет, то показываем по-английски.

pub mod file;

include!(concat!(env!("OUT_DIR"), "/texts.rs"));

pub type Texts = &'static [(&'static str, &'static [(&'static str, &'static str)])];

pub fn page(code: &str) -> &'static str {
    PAGES.iter().find(|(c, _)| *c == code).expect("такой язык есть").1
}

fn own(all: Texts, lang: &str, key: &str) -> Option<&'static str> {
    all.iter().find(|(c, _)| *c == lang)?.1.iter().find(|(k, _)| *k == key).map(|(_, t)| *t)
}

pub fn text(all: Texts, lang: &str, key: &'static str) -> &'static str {
    own(all, lang, key).or_else(|| own(all, "en", key)).unwrap_or(key)
}

/// Язык из тех, что есть: `pt-BR` подойдёт и `pt`. Нет такого — английский.
pub fn pick(want: &str) -> &'static str {
    let find = |w: &str| NAMES.iter().map(|(c, _)| *c).find(|c| c.eq_ignore_ascii_case(w));
    find(want).or_else(|| find(want.split(['-', '_']).next()?)).unwrap_or("en")
}

/// Ставит значения на место `{1}`, `{2}`. Порядок в переводе может быть любым.
pub fn fill<S: AsRef<str>>(text: &str, with: &[S]) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some(i) = rest.find('{') {
        let (before, at) = rest.split_at(i);
        out += before;
        match place(at).and_then(|(n, len)| Some((with.get(n)?, len))) {
            Some((v, len)) => {
                out += v.as_ref();
                rest = &at[len..];
            }
            None => {
                out.push('{');
                rest = &at[1..];
            }
        }
    }
    out + rest
}

/// `{2}…` → номер с нуля и длина.
fn place(s: &str) -> Option<(usize, usize)> {
    let end = s.find('}')?;
    Some((s[1..end].parse::<usize>().ok()?.checked_sub(1)?, end + 1))
}

fn cyrillic(s: &str) -> bool {
    s.contains(|c| ('\u{400}'..='\u{4ff}').contains(&c))
}

/// Самая длинная наша ошибка намного короче. Длиннее бывает только присланное чужим, а разбор такого занял бы процессор.
const LONG: usize = 4 << 10;

/// Ошибка сервера на языке человека. В коде и журнале ошибки по-русски, а здесь фраза узнаётся по образцу из
/// раздела `[errors]`: ошибка проходит через много слоёв обычной строкой, и к ней по дороге дописывают причину.
/// Незнакомая часть остаётся как есть.
pub fn error(lang: &str, text: &str) -> String {
    if lang == "ru" || text.len() > LONG { text.into() } else { turn(lang, text, 32, &mut 2000) }
}

/// `left` — сколько ещё сравнений с образцами позволено: на странной фразе их набралось бы на секунды.
fn turn(lang: &str, mut text: &str, deep: u8, left: &mut u32) -> String {
    let mut out = String::new();
    'phrase: while deep > 0 && *left > 0 && cyrillic(text) {
        *left -= 1;
        if let Some((key, parts)) = known(text) {
            let parts: Vec<String> = parts.iter().map(|p| turn(lang, p, deep - 1, left)).collect();
            return out + &fill(self::text(ERRORS, lang, key), &parts);
        }
        // Фразы подряд: первая знакома или в ней нечего переводить.
        for mark in [". ", "; ", ": ", ", ", "\n"] {
            for (i, _) in text.match_indices(mark) {
                let a = &text[..i];
                if cyrillic(a) {
                    if *left == 0 {
                        break 'phrase;
                    }
                    *left -= 1;
                    if known(a).is_none() {
                        continue;
                    }
                }
                out += &turn(lang, a, deep - 1, left);
                out += mark;
                text = &text[i + mark.len()..];
                continue 'phrase;
            }
        }
        break;
    }
    out + text
}

/// Самый подробный образец, под который подходит вся фраза, и то, что стояло на местах `{1}`, `{2}`.
fn known(text: &str) -> Option<(&'static str, Vec<&str>)> {
    let ru = ERRORS.iter().find(|(c, _)| *c == "ru")?.1;
    let fits = ru.iter().filter_map(|(k, t)| fit(t, text).map(|(weight, parts)| (weight, *k, parts)));
    fits.max_by_key(|f| f.0).map(|(_, k, parts)| (k, parts))
}

fn fit<'a>(sample: &str, text: &'a str) -> Option<(usize, Vec<&'a str>)> {
    let (mut sample, mut text, mut weight, mut parts) = (sample, text, 0, vec![]);
    loop {
        let at = sample.match_indices('{').find_map(|(i, _)| Some((i, place(&sample[i..])?)));
        let Some((i, (n, len))) = at else { return (sample == text).then_some((weight + sample.len(), parts)) };
        text = text.strip_prefix(&sample[..i])?;
        weight += i;
        sample = &sample[i + len..];
        // До следующего места: последний кусок ищем с конца, остальные — первый подходящий.
        let next = sample.match_indices('{').find(|(i, _)| place(&sample[*i..]).is_some()).map(|(i, _)| i);
        let end = match next {
            None => text.len().checked_sub(sample.len()).filter(|e| text.is_char_boundary(*e) && text[*e..] == *sample)?,
            Some(i) => text.find(&sample[..i])?,
        };
        if parts.len() <= n {
            parts.resize(n + 1, "");
        }
        parts[n] = &text[..end];
        text = &text[end..];
    }
}

#[cfg(test)]
mod tests;
