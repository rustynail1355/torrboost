//! Правка текста файла: меняются только нужные строки, комментарии и порядок остаются как были.

/// Одна строка файла: раздел, имя, значение.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub section: String,
    pub key: String,
    pub val: String,
}

impl Edit {
    /// `name` — «раздел.имя».
    pub fn new(name: &str, val: &str) -> Edit {
        let (section, key) = name.split_once('.').unwrap_or(("", name));
        Edit { section: section.into(), key: key.into(), val: val.into() }
    }

    fn line(&self) -> String {
        format!("{} = {}", self.key, self.val).trim_end().into()
    }
}

/// Те же строки для ручной правки, когда файл закрыт от записи.
pub fn lines_of(edits: &[Edit]) -> String {
    let (mut out, mut section) = (vec![], "");
    for e in edits {
        if e.section != section {
            section = &e.section;
            out.push(format!("[{section}]"));
        }
        out.push(e.line());
    }
    out.join("\n")
}

/// Отрезает пояснение: `#` в начале или после пробела. В кавычках и внутри слова `#` — обычный
/// знак: он бывает в паролях и адресах.
pub fn cut_comment(line: &str) -> &str {
    let (mut quoted, mut before) = (false, ' ');
    for (i, c) in line.char_indices() {
        if c == '"' {
            quoted = !quoted && line[i + 1..].contains('"');
        }
        if c == '#' && !quoted && matches!(before, ' ' | '\t') {
            return &line[..i];
        }
        before = c;
    }
    line
}

/// `until  5   min` и `until 5 min` — одно имя.
pub fn one_space(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Заголовок раздела.
pub fn head(line: &str) -> Option<String> {
    Some(line.strip_prefix('[')?.strip_suffix(']')?.trim().to_lowercase())
}

#[derive(Clone, Default)]
struct Row {
    section: String,
    key: String,
    head: bool,
    /// Выключенная строка образца: `#size = 64 MB`.
    off: bool,
    /// `listen 10.8.0.2:50000` без знака «=»: имени у такой строки нет, но адрес задать хотели.
    torn: bool,
}

pub struct Text {
    lines: Vec<String>,
    nl: &'static str,
    bom: &'static str,
}

impl std::fmt::Display for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}{}{}", self.bom, self.lines.join(self.nl), self.nl)
    }
}

impl Text {
    pub fn new(text: &str) -> Text {
        let (bom, text) = text.strip_prefix('\u{feff}').map_or(("", text), |t| ("\u{feff}", t));
        let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
        Text { lines: text.lines().map(Into::into).collect(), nl, bom }
    }

    fn rows(&self) -> Vec<Row> {
        let mut section = String::new();
        let row = |line: &String| {
            let mut s = cut_comment(line).trim();
            if let Some(name) = head(s) {
                section = name;
                return Row { section: section.clone(), head: true, ..Row::default() };
            }
            if crate::conf::broken_head(s) {
                section = String::new(); // как при чтении: строки ниже — не из прежнего раздела
                return Row::default();
            }
            let mut row = Row { section: section.clone(), ..Row::default() };
            if s.is_empty() {
                // «# слово» с пробелом — пояснение, а не строка.
                match line.trim().strip_prefix('#') {
                    Some(rest) if !rest.is_empty() && !rest.starts_with([' ', '\t', '#', '[']) => (s, row.off) = (rest, true),
                    _ => return row,
                }
            }
            if let Some((key, _)) = s.split_once('=') {
                row.key = one_space(key);
                if row.section != "vars" {
                    row.key = row.key.to_lowercase(); // как при чтении
                }
            }
            row.torn = !row.off && row.section == "network" && row.key != "listen" && crate::conf::is_listen(s);
            row
        };
        self.lines.iter().map(row).collect()
    }

    /// Номер строки, после которой в разделе ставить новую; раздела нет — дописывает его.
    fn place(&mut self, section: &str) -> usize {
        let mut at = None;
        for (i, r) in self.rows().iter().enumerate().filter(|(_, r)| r.section == section && (r.head || !r.key.is_empty())) {
            if r.head && at.is_some() {
                break; // второй такой же раздел
            }
            at = Some(i);
        }
        at.unwrap_or_else(|| {
            if self.lines.last().is_some_and(|l| !l.trim().is_empty()) {
                self.lines.push(String::new());
            }
            self.lines.push(format!("[{section}]"));
            self.lines.len() - 1
        })
    }

    pub fn set(&mut self, e: &Edit) {
        self.mend(&e.section, &e.key);
        let rows = self.rows();
        let find = |off| rows.iter().position(|r| !r.head && r.section == e.section && r.key == e.key && r.off == off);
        match find(false).or_else(|| find(true)) {
            Some(i) => self.lines[i] = with_value(&self.lines[i], &e.val, rows[i].off),
            None => {
                let at = self.place(&e.section);
                self.lines.insert(at + 1, e.line());
            }
        }
    }

    /// Заменяет все строки раздела, для которых `mine` истинно: правила скорости или свои
    /// переменные. Пустой список выключает их, а не удаляет.
    pub fn set_block(&mut self, section: &str, mine: fn(&str) -> bool, block: &[Edit]) {
        let rows = self.rows();
        let all = || (0..rows.len()).filter(|&i| rows[i].section == section && !rows[i].key.is_empty() && mine(&rows[i].key));
        let old: Vec<usize> = all().filter(|&i| !rows[i].off).collect();
        if block.is_empty() {
            old.iter().for_each(|&i| self.off(i));
            return;
        }
        let line = |e: &Edit| match old.iter().find(|&&i| rows[i].key == e.key) {
            Some(&i) => with_value(&self.lines[i], &e.val, false),
            None => e.line(),
        };
        let add: Vec<String> = block.iter().map(line).collect();
        if old.iter().map(|&i| &rows[i].key).eq(block.iter().map(|e| &e.key)) {
            old.iter().zip(add).for_each(|(&i, l)| self.lines[i] = l);
            return;
        }
        let at = old.first().copied().or_else(|| all().next()).unwrap_or_else(|| self.place(section) + 1);
        old.iter().rev().for_each(|&i| drop(self.lines.remove(i)));
        self.lines.splice(at..at, add);
    }

    fn off(&mut self, i: usize) {
        self.lines[i] = format!("#{}", self.lines[i].trim_start());
    }

    /// Адрес для пиров задают заново: прежняя строка без «=» больше не должна останавливать закачку.
    fn mend(&mut self, section: &str, key: &str) {
        if (section, key) == ("network", "listen") {
            let rows = self.rows();
            (0..rows.len()).filter(|&i| rows[i].torn).for_each(|i| self.off(i));
        }
    }

    /// Выключает строку вместе с повторами ниже: действует обычное значение.
    pub fn unset(&mut self, name: &str) {
        name.split_once('.').into_iter().for_each(|(s, k)| self.mend(s, k));
        for (i, r) in self.rows().iter().enumerate() {
            if !r.head && !r.off && name.split_once('.') == Some((r.section.as_str(), r.key.as_str())) {
                self.off(i);
            }
        }
    }
}

/// Ставит в строку новое значение и включает её. Пояснение справа остаётся на прежнем месте.
fn with_value(line: &str, val: &str, off: bool) -> String {
    let len = |s: &str| s.chars().count();
    let line = if off { line.replacen('#', "", 1) } else { line.into() };
    let (name, rest) = line.split_once('=').unwrap_or((&line, ""));
    let old = cut_comment(rest);
    let lead = if old.trim().is_empty() { " " } else { &old[..old.len() - old.trim_start().len()] };
    let out = format!("{name}={lead}{val}").trim_end().to_string();
    if old.len() == rest.len() {
        return out;
    }
    let pad = (len(name) + 1 + len(old) + off as usize).saturating_sub(len(&out)).max(1);
    format!("{out}{}{}", " ".repeat(pad), &rest[old.len()..])
}
