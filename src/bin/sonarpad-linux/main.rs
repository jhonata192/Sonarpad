//! Sonarpad for Linux — accessible terminal edition.
//!
//! The Windows application is a native Win32 GUI (160k lines). This binary is
//! the Linux port foundation: it reads the document formats Sonarpad is known
//! for (plain text with legacy encodings, DOCX, ODT, EPUB, HTML) and provides
//! a screen-reader friendly line editor (Orca/NVDA-friendly: plain stdin/stdout,
//! numbered lines, no curses). GUI parity is tracked in LINUX.md.

use std::env;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod openrouter;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sonarpad: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        None | Some("-h") | Some("--help") | Some("help") => {
            print!("{HELP}");
            Ok(())
        }
        Some("--version") | Some("-V") => {
            println!("sonarpad-linux {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("cat") => {
            let path = args.get(1).ok_or("usage: sonarpad-linux cat <file>")?;
            print!("{}", read_document(Path::new(path))?);
            Ok(())
        }
        Some("models") => {
            let (video, tts, live) = openrouter::list_free_models();
            println!("OpenRouter free models{}:", if live { " (live catalog)" } else { " (built-in list; catalog unreachable)" });
            println!("\nVideo -> description text (select with --model):");
            for m in &video { println!("  {m}{}", if m == openrouter::DEFAULT_VIDEO_MODEL { "  (default)" } else { "" }); }
            println!("\nText -> speech TTS (select with --tts-model):");
            for m in &tts { println!("  {m}{}", if m == openrouter::DEFAULT_TTS_MODEL { "  (default)" } else { "" }); }
            Ok(())
        }
        Some("describe") => {
            let (opts, positional) = parse_ad_args(&args[1..])?;
            let file = positional.first().ok_or("usage: sonarpad-linux describe <video> [--model M]")?;
            let client = openrouter::Client::new(opts.api_key)?;
            println!("{}", client.describe_video(&opts.video_model, Path::new(file), &opts.language, 0.0)?);
            Ok(())
        }
        Some("tts") => {
            let (opts, positional) = parse_ad_args(&args[1..])?;
            let text = positional.join(" ");
            if text.is_empty() { return Err("usage: sonarpad-linux tts <text> -o out.mp3".into()); }
            let out = opts.output.ok_or("tts needs -o <file.mp3>")?;
            let client = openrouter::Client::new(opts.api_key)?;
            let audio = client.synthesize(&opts.tts_model, &text, &opts.voice)?;
            fs::write(&out, audio).map_err(|e| e.to_string())?;
            println!("wrote {}", out.display());
            Ok(())
        }
        Some("ad") => {
            let (opts, positional) = parse_ad_args(&args[1..])?;
            let file = positional.first().ok_or("usage: sonarpad-linux ad <video> -o <output.mp4>")?;
            let out = opts.output.clone().ok_or("ad needs -o <output.mp4>")?;
            let client = openrouter::Client::new(opts.api_key.clone())?;
            let script = openrouter::audio_describe(&client, Path::new(file), &out, &opts.ad)?;
            println!("mixed film: {}\ndescription script: {}", out.display(), script.display());
            Ok(())
        }
        Some("edit") => {
            let path = args.get(1).ok_or("usage: sonarpad-linux edit <file>")?;
            edit(Path::new(path))
        }
        Some(other) if !other.starts_with('-') => edit(Path::new(other)),
        Some(other) => Err(format!("unknown option {other}; try --help")),
    }
}

const HELP: &str = "\
Sonarpad for Linux (accessible terminal edition)

Usage:
  sonarpad-linux cat <file>    Print a document as text
                               (.txt .md .docx .odt .epub .html)
  sonarpad-linux edit <file>   Open the line editor (creates .txt if missing)
  sonarpad-linux <file>        Same as edit
  sonarpad-linux --version

Audio description (OpenRouter, bring your own free key):
  export OPENROUTER_API_KEY=sk-or-...
  sonarpad-linux models                 List free video + TTS models
  sonarpad-linux describe <video>       Describe one clip as text
  sonarpad-linux tts <text> -o out.mp3  Synthesize speech
  sonarpad-linux ad <film> -o out.mp4   Describe + narrate + mix over film
  Options: --model M --tts-model M --voice V --language L
           --chunk-seconds N (default 60) --api-key K --allow-paid

Editor commands (one per line):
  l [start] [end]   list numbered lines
  a <text>          append a line
  i <n> <text>      insert before line n
  d <n>             delete line n
  r <n> <text>      replace line n
  /<text>           search (case-insensitive)
  w                 save
  q                 quit (warns if unsaved; q! forces)
  h                 help
";

/// Read a supported document and return plain text.
pub fn read_document(path: &Path) -> Result<String, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "docx" => read_zip_xml(path, &["word/document.xml"]),
        "odt" | "odp" => read_zip_xml(path, &["content.xml"]),
        "epub" => read_epub(path),
        "html" | "htm" => Ok(strip_html(&decode_text(&read_bytes(path)?))),
        _ => Ok(decode_text(&read_bytes(path)?)),
    }
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

/// Decode UTF-8/UTF-16 (BOM) or fall back to Windows-1252, like the
/// Windows build does for legacy text files.
pub fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned(),
    }
}

fn read_zip_xml(path: &Path, entries: &[&str]) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("invalid zip: {e}"))?;
    let mut out = String::new();
    for name in entries {
        let mut entry = zip
            .by_name(name)
            .map_err(|_| format!("{name} not found in {}", path.display()))?;
        let mut xml = String::new();
        entry
            .read_to_string(&mut xml)
            .map_err(|e| format!("cannot read {name}: {e}"))?;
        out.push_str(&xml_to_text(&xml));
    }
    Ok(out)
}

fn read_epub(path: &Path) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("invalid epub: {e}"))?;
    // Spine order needs OPF parsing; chapter files sorted by name is a
    // documented approximation for this foundation build (see LINUX.md).
    let mut names: Vec<String> = (0..zip.len())
        .filter_map(|i| zip.by_index(i).ok().map(|f| f.name().to_owned()))
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            (l.ends_with(".xhtml") || l.ends_with(".html") || l.ends_with(".htm"))
                && !l.contains("nav")
                && !l.contains("toc")
        })
        .collect();
    names.sort();
    let mut out = String::new();
    for name in names {
        if let Ok(mut entry) = zip.by_name(&name) {
            let mut html = String::new();
            if entry.read_to_string(&mut html).is_ok() {
                let text = strip_html(&html);
                if !text.trim().is_empty() {
                    out.push_str(text.trim());
                    out.push_str("\n\n");
                }
            }
        }
    }
    if out.trim().is_empty() {
        return Err("no readable chapters found in epub".into());
    }
    Ok(out)
}

/// Extract text nodes from Word/ODF XML, turning paragraph ends into newlines.
pub fn xml_to_text(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        out.push_str(&decode_entities(&rest[..lt]));
        let Some(gt) = rest[lt..].find('>') else { break };
        let tag = &rest[lt + 1..lt + gt];
        let name = tag.trim_start_matches('/').split([' ', '/']).next().unwrap_or("");
        if (tag.starts_with('/') && matches!(name, "w:p" | "text:p" | "text:h"))
            || matches!(name, "w:br" | "text:line-break")
        {
            out.push('\n');
        } else if name == "w:tab" || name == "text:tab" {
            out.push('\t');
        }
        rest = &rest[lt + gt + 1..];
    }
    out.push_str(&decode_entities(rest));
    out
}

pub fn strip_html(html: &str) -> String {
    let mut with_breaks = String::with_capacity(html.len());
    let lower = html.to_ascii_lowercase();
    // Drop script/style bodies.
    let mut cleaned = String::new();
    let mut rest = html;
    let mut rest_lower = lower.as_str();
    loop {
        let script = rest_lower.find("<script");
        let style = rest_lower.find("<style");
        let (pos, close) = match (script, style) {
            (Some(a), Some(b)) if a < b => (a, "</script>"),
            (Some(a), None) => (a, "</script>"),
            (_, Some(b)) => (b, "</style>"),
            (None, None) => break,
        };
        cleaned.push_str(&rest[..pos]);
        match rest_lower[pos..].find(close) {
            Some(end) => {
                let skip = pos + end + close.len();
                rest = &rest[skip..];
                rest_lower = &rest_lower[skip..];
            }
            None => {
                rest = "";
                break;
            }
        }
    }
    cleaned.push_str(rest);
    for chunk in cleaned.split('<') {
        if let Some(gt) = chunk.find('>') {
            let tag = chunk[..gt].trim().trim_start_matches('/').to_ascii_lowercase();
            let name = tag.split_whitespace().next().unwrap_or("");
            if matches!(name, "p" | "br" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                with_breaks.push('\n');
            }
            with_breaks.push_str(&chunk[gt + 1..]);
        } else {
            with_breaks.push_str(chunk);
        }
    }
    let text = decode_entities(&with_breaks);
    // Collapse 3+ blank lines.
    let mut out = String::new();
    let mut blanks = 0;
    for line in text.lines() {
        if line.trim().is_empty() {
            blanks += 1;
            if blanks > 1 {
                continue;
            }
        } else {
            blanks = 0;
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

pub fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let Some(semi) = rest[amp..].find(';').filter(|&i| i <= 10) else {
            out.push('&');
            rest = &rest[amp + 1..];
            continue;
        };
        let ent = &rest[amp + 1..amp + semi];
        let decoded = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => out.push(c),
            None => out.push_str(&rest[amp..=amp + semi]),
        }
        rest = &rest[amp + semi + 1..];
    }
    out.push_str(rest);
    out
}

struct Editor {
    path: PathBuf,
    lines: Vec<String>,
    dirty: bool,
}

impl Editor {
    fn save(&mut self) -> Result<(), String> {
        let mut text = self.lines.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        // Atomic-ish save: write temp in same dir, then rename.
        let tmp = self.path.with_file_name(format!(".{}.sonarpad-tmp-{}", self.path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
        fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        if let Ok(meta) = fs::metadata(&self.path) {
            let _ = fs::set_permissions(&tmp, meta.permissions());
        }
        fs::rename(&tmp, &self.path)
            .map_err(|e| format!("cannot replace {}: {e}", self.path.display()))?;
        self.dirty = false;
        Ok(())
    }
}

fn edit(path: &Path) -> Result<(), String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if !matches!(ext.as_str(), "" | "txt" | "md" | "markdown" | "log" | "csv" | "json" | "toml" | "yaml" | "yml" | "ini" | "cfg" | "rs" | "py" | "js" | "sh") {
        return Err(format!(
            "editing .{ext} is not supported yet on Linux; use `cat` to read it (see LINUX.md)"
        ));
    }
    let initial = if path.exists() {
        read_document(path)?
    } else {
        String::new()
    };
    let mut ed = Editor {
        path: path.to_path_buf(),
        lines: initial.lines().map(str::to_owned).collect(),
        dirty: false,
    };
    println!(
        "Sonarpad Linux — {} ({} lines). Type h for help.",
        path.display(),
        ed.lines.len()
    );
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let cmd = line.trim_end();
        let (word, rest) = match cmd.split_once(char::is_whitespace) {
            Some((w, r)) => (w, r.trim_start()),
            None => (cmd, ""),
        };
        match word {
            "" => {}
            "h" | "help" => print!("{HELP}"),
            "l" | "list" => {
                let mut it = rest.split_whitespace();
                let start: usize = it.next().and_then(|v| v.parse().ok()).unwrap_or(1);
                let end: usize = it.next().and_then(|v| v.parse().ok()).unwrap_or(ed.lines.len());
                for (idx, text) in ed.lines.iter().enumerate() {
                    let n = idx + 1;
                    if n >= start && n <= end {
                        println!("{n}: {text}");
                    }
                }
            }
            "a" | "append" => {
                ed.lines.push(rest.to_owned());
                ed.dirty = true;
                println!("{}: {}", ed.lines.len(), rest);
            }
            "i" | "insert" => match parse_n_text(rest) {
                Some((n, text)) if n >= 1 && n <= ed.lines.len() + 1 => {
                    ed.lines.insert(n - 1, text.to_owned());
                    ed.dirty = true;
                }
                _ => println!("usage: i <line> <text>"),
            },
            "d" | "delete" => match rest.parse::<usize>() {
                Ok(n) if n >= 1 && n <= ed.lines.len() => {
                    let removed = ed.lines.remove(n - 1);
                    ed.dirty = true;
                    println!("deleted {n}: {removed}");
                }
                _ => println!("usage: d <line>"),
            },
            "r" | "replace" => match parse_n_text(rest) {
                Some((n, text)) if n >= 1 && n <= ed.lines.len() => {
                    ed.lines[n - 1] = text.to_owned();
                    ed.dirty = true;
                }
                _ => println!("usage: r <line> <text>"),
            },
            "w" | "save" => match ed.save() {
                Ok(()) => println!("saved {}", ed.path.display()),
                Err(e) => println!("{e}"),
            },
            "q" | "quit" => {
                if ed.dirty {
                    println!("unsaved changes; w to save, q! to quit anyway");
                } else {
                    break;
                }
            }
            "q!" => break,
            _ if cmd.starts_with('/') => {
                let needle = cmd[1..].to_lowercase();
                let mut found = 0;
                for (idx, text) in ed.lines.iter().enumerate() {
                    if text.to_lowercase().contains(&needle) {
                        println!("{}: {text}", idx + 1);
                        found += 1;
                    }
                }
                if found == 0 {
                    println!("not found: {}", &cmd[1..]);
                }
            }
            _ => println!("unknown command; h for help"),
        }
        stdout.flush().ok();
    }
    Ok(())
}

fn parse_n_text(rest: &str) -> Option<(usize, &str)> {
    let (n, text) = rest.split_once(char::is_whitespace)?;
    Some((n.parse().ok()?, text.trim_start()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf16_and_cp1252() {
        assert_eq!(decode_text(&[0xFF, 0xFE, b'a', 0, b'b', 0]), "ab");
        assert_eq!(decode_text(b"caf\xe9"), "café");
        assert_eq!(decode_text(b"\xef\xbb\xbfhi"), "hi");
    }

    #[test]
    fn xml_paragraphs_become_lines() {
        let xml = "<w:p><w:r><w:t>Olá &amp; tchau</w:t></w:r></w:p><w:p><w:t>fim</w:t></w:p>";
        assert_eq!(xml_to_text(xml), "Olá & tchau\nfim\n");
    }

    #[test]
    fn html_strips_tags_and_scripts() {
        let html = "<html><script>var x=1;</script><body><h1>Título</h1><p>Um&nbsp;dois</p></body></html>";
        let text = strip_html(html);
        assert!(text.contains("Título"));
        assert!(text.contains("Um dois"));
        assert!(!text.contains("var x"));
    }

    #[test]
    fn entities_numeric() {
        assert_eq!(decode_entities("&#231;&#xE3;o"), "ção");
    }
}

struct CliAd {
    allow_paid: bool,
    api_key: Option<String>,
    output: Option<PathBuf>,
    video_model: String,
    tts_model: String,
    voice: String,
    language: String,
    ad: openrouter::AdOptions,
}

fn parse_ad_args(args: &[String]) -> Result<(CliAd, Vec<String>), String> {
    let mut cli = CliAd {
        allow_paid: false,
        api_key: None,
        output: None,
        video_model: openrouter::DEFAULT_VIDEO_MODEL.into(),
        tts_model: openrouter::DEFAULT_TTS_MODEL.into(),
        voice: String::new(),
        language: "Brazilian Portuguese".into(),
        ad: openrouter::AdOptions {
            video_model: openrouter::DEFAULT_VIDEO_MODEL.into(),
            tts_model: openrouter::DEFAULT_TTS_MODEL.into(),
            voice: String::new(),
            language: "Brazilian Portuguese".into(),
            chunk_seconds: 60,
        },
    };
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let take = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i).cloned().ok_or_else(|| format!("missing value for {}", args[*i - 1]))
        };
        match args[i].as_str() {
            "--api-key" => cli.api_key = Some(take(&mut i)?),
            "--allow-paid" => cli.allow_paid = true,
            "-o" | "--output" => cli.output = Some(PathBuf::from(take(&mut i)?)),
            "--model" => cli.video_model = take(&mut i)?,
            "--tts-model" => cli.tts_model = take(&mut i)?,
            "--voice" => cli.voice = take(&mut i)?,
            "--language" => cli.language = take(&mut i)?,
            "--chunk-seconds" => {
                cli.ad.chunk_seconds = take(&mut i)?.parse().map_err(|_| "invalid --chunk-seconds")?;
                if cli.ad.chunk_seconds == 0 { return Err("--chunk-seconds must be > 0".into()); }
            }
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            other => positional.push(other.to_owned()),
        }
        i += 1;
    }
    if !cli.allow_paid {
        for (kind, model, list) in [
            ("video", &cli.video_model, openrouter::FREE_VIDEO_MODELS),
            ("tts", &cli.tts_model, openrouter::FREE_TTS_MODELS),
        ] {
            if !list.contains(&model.as_str()) && !model.ends_with(":free") {
                return Err(format!(
                    "{kind} model {model} is not a free (:free) model; run `models` or pass --allow-paid"
                ));
            }
        }
    }
    cli.ad.video_model.clone_from(&cli.video_model);
    cli.ad.tts_model.clone_from(&cli.tts_model);
    cli.ad.voice.clone_from(&cli.voice);
    cli.ad.language.clone_from(&cli.language);
    Ok((cli, positional))
}
