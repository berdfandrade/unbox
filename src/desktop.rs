//! Minimal reader/writer for freedesktop `.desktop` files.
//! Keeps the original lines so comments, translations and actions survive a rewrite.

pub struct DesktopFile {
    lines: Vec<String>,
}

const MAIN: &str = "[Desktop Entry]";

impl DesktopFile {
    pub fn parse(text: &str) -> Self {
        Self { lines: text.lines().map(str::to_owned).collect() }
    }

    pub fn new_application(name: &str, exec: &str, icon: Option<&str>) -> Self {
        let mut f = Self { lines: vec![MAIN.to_owned()] };
        f.set("Type", "Application");
        f.set("Name", name);
        f.set("Exec", exec);
        if let Some(icon) = icon {
            f.set("Icon", icon);
        }
        f.set("Terminal", "false");
        f.set("Categories", "Utility;");
        f
    }

    /// Range of line indices that belong to `[Desktop Entry]` (excluding the header).
    fn main_range(&self) -> Option<(usize, usize)> {
        let start = self.lines.iter().position(|l| l.trim() == MAIN)? + 1;
        let end = self.lines[start..]
            .iter()
            .position(|l| l.trim_start().starts_with('['))
            .map_or(self.lines.len(), |i| start + i);
        Some((start, end))
    }

    fn find(&self, key: &str) -> Option<usize> {
        let (s, e) = self.main_range()?;
        (s..e).find(|&i| split_kv(&self.lines[i]).is_some_and(|(k, _)| k == key))
    }

    pub fn get(&self, key: &str) -> Option<String> {
        let i = self.find(key)?;
        split_kv(&self.lines[i]).map(|(_, v)| v.to_owned()).filter(|v| !v.is_empty())
    }

    pub fn set(&mut self, key: &str, value: &str) {
        let line = format!("{key}={value}");
        match self.find(key) {
            Some(i) => self.lines[i] = line,
            None => match self.main_range() {
                Some((start, mut end)) => {
                    // Keep new keys with the group, not after its trailing blank lines.
                    while end > start && self.lines[end - 1].trim().is_empty() {
                        end -= 1;
                    }
                    self.lines.insert(end, line)
                }
                None => {
                    self.lines.insert(0, line);
                    self.lines.insert(0, MAIN.to_owned());
                }
            },
        }
    }

    pub fn remove(&mut self, key: &str) {
        while let Some(i) = self.find(key) {
            self.lines.remove(i);
        }
    }

    pub fn is_launchable_app(&self) -> bool {
        self.main_range().is_some()
            && self.get("Type").as_deref() == Some("Application")
            && self.get("NoDisplay").as_deref() != Some("true")
            && self.get("Hidden").as_deref() != Some("true")
            && self.get("Exec").is_some()
    }

    /// Program part of `Exec=` (first token, skipping an `env VAR=x` prefix), unquoted.
    pub fn exec_program(&self) -> Option<String> {
        let exec = self.get("Exec")?;
        let (start, end) = program_span(&exec)?;
        Some(unquote(&exec[start..end]))
    }

    /// Replace the program of every `Exec=` line (main entry and actions), keeping arguments.
    pub fn retarget_exec(&mut self, program: &str) {
        let quoted = quote_exec_arg(program);
        for line in &mut self.lines {
            let Some(("Exec", value)) = split_kv(line) else { continue };
            let value = value.to_owned();
            if let Some((s, e)) = program_span(&value) {
                *line = format!("Exec={}{}{}", &value[..s], quoted, &value[e..]);
            }
        }
    }

    pub fn to_text(&self) -> String {
        let mut s = self.lines.join("\n");
        s.push('\n');
        s
    }
}

fn split_kv(line: &str) -> Option<(&str, &str)> {
    let t = line.trim_start();
    if t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    let (k, v) = t.split_once('=')?;
    Some((k.trim(), v.trim()))
}

/// Byte span of the program token in an Exec value.
fn program_span(exec: &str) -> Option<(usize, usize)> {
    let mut pos = 0;
    let mut saw_env = false;
    loop {
        let rest = &exec[pos..];
        let skip = rest.len() - rest.trim_start().len();
        let start = pos + skip;
        if start >= exec.len() {
            return None;
        }
        let end = token_end(exec, start);
        let tok = &exec[start..end];
        if !saw_env && tok == "env" {
            saw_env = true;
        } else if !(saw_env && tok.contains('=') && !tok.starts_with('"')) {
            return Some((start, end));
        }
        pos = end;
    }
}

fn token_end(s: &str, start: usize) -> usize {
    let bytes = s.as_bytes();
    if bytes[start] == b'"' {
        let mut i = start + 1;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i += 2,
                b'"' => return (i + 1).min(s.len()),
                _ => i += 1,
            }
        }
        s.len()
    } else {
        s[start..].find(char::is_whitespace).map_or(s.len(), |i| start + i)
    }
}

fn unquote(tok: &str) -> String {
    let Some(inner) = tok.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else {
        return tok.to_owned();
    };
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Quote one Exec argument per the Desktop Entry spec (and escape for a string value).
pub fn quote_exec_arg(arg: &str) -> String {
    const RESERVED: &str = " \t\n\"'\\><~|&;$*?#()`";
    let quoted = if arg.chars().any(|c| RESERVED.contains(c)) {
        let mut q = String::from("\"");
        for c in arg.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                q.push('\\');
            }
            q.push(c);
        }
        q.push('"');
        q
    } else {
        arg.to_owned()
    };
    // String-value level escaping: a literal backslash is written as `\\`.
    quoted.replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retargets_all_exec_lines_and_keeps_args() {
        let mut f = DesktopFile::parse(
            "[Desktop Entry]\nName=Lumen\nExec=AppRun --flag %U\nIcon=lumen\n\n[Desktop Action new]\nExec=lumen --new-window\n",
        );
        f.retarget_exec("/home/u/Aplicativos/Lumen/Lumen.AppImage");
        let t = f.to_text();
        assert!(t.contains("Exec=/home/u/Aplicativos/Lumen/Lumen.AppImage --flag %U\n"));
        assert!(t.contains("Exec=/home/u/Aplicativos/Lumen/Lumen.AppImage --new-window\n"));
    }

    #[test]
    fn quotes_paths_with_spaces_and_skips_env() {
        let mut f = DesktopFile::parse("[Desktop Entry]\nExec=env FOO=1 \"my app\" %f\n");
        assert_eq!(f.exec_program().as_deref(), Some("my app"));
        f.retarget_exec("/home/u/Área de trabalho/app");
        assert_eq!(f.get("Exec").unwrap(), "env FOO=1 \"/home/u/Área de trabalho/app\" %f");
    }

    #[test]
    fn set_get_remove_only_touch_main_group() {
        let mut f = DesktopFile::parse("[Desktop Entry]\nName=A\nTryExec=a\n[Other]\nName=B\n");
        assert_eq!(f.get("Name").as_deref(), Some("A"));
        f.remove("TryExec");
        f.set("Icon", "/x.png");
        assert_eq!(f.to_text(), "[Desktop Entry]\nName=A\nIcon=/x.png\n[Other]\nName=B\n");
    }
}
