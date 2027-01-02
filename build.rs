//! Compile-time Web Asset Optimizer (Minifier + Brotli & Level-9 Gzip Pre-Compressor + ETag Hasher).
//!
//! Runs automatically during `cargo build` on both Windows and Raspberry Pi 4B (ARM64)
//! with ZERO runtime CPU overhead when serving clients over slow links.

use flate2::{write::GzEncoder, Compression};
use std::env;
use std::fs;
use std::io::Write;
use std::path::Path;

fn main() {
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR not set");
    let out_path = Path::new(&out_dir);

    let watch_files = [
        "src/web/static/index.html",
        "src/web/static/style.css",
        "src/web/static/app.js",
        "src/web/static/audio-worklet.js",
        "src/web/static/logo.svg",
        "src/web/static/logo.png",
        "build.rs",
    ];
    for src in &watch_files {
        println!("cargo:rerun-if-changed={}", src);
    }

    let mut manifest_rs = String::new();

    // 1. Optimize app logo.svg & hash logo.png first so versioned URLs can be injected everywhere
    let logo_svg_raw = fs::read_to_string("src/web/static/logo.svg").expect("read logo.svg");
    let logo_svg_min = optimize_svg(&logo_svg_raw);
    let logo_svg_ver = fnv1a_short_ver(logo_svg_min.as_bytes());

    let logo_png_bytes = fs::read("src/web/static/logo.png").expect("read logo.png");
    let logo_png_ver = fnv1a_short_ver(&logo_png_bytes);

    // 2. Minify worklet & CSS first so their content hashes can be injected into app.js & index.html
    let worklet_raw = fs::read_to_string("src/web/static/audio-worklet.js").expect("read worklet");
    let worklet_min = minify_js(&worklet_raw);
    let worklet_ver = fnv1a_short_ver(worklet_min.as_bytes());

    let css_raw = fs::read_to_string("src/web/static/style.css").expect("read style.css");
    let css_min = minify_css(&css_raw);
    let css_ver = fnv1a_short_ver(css_min.as_bytes());

    // 3. Inject versioned worklet & logo URLs into app.js before minifying/hashing
    let app_raw = fs::read_to_string("src/web/static/app.js")
        .expect("read app.js")
        .replace(
            "'/audio-worklet.js'",
            &format!("'/audio-worklet.js?v={}'", worklet_ver),
        )
        .replace("\"/logo.svg\"", &format!("\"/logo.svg?v={}\"", logo_svg_ver))
        .replace("'/logo.svg'", &format!("'/logo.svg?v={}'", logo_svg_ver));
    let app_min = minify_js(&app_raw);
    let app_ver = fnv1a_short_ver(app_min.as_bytes());

    // 4. Minified PWA manifest.json (SVG primary + PNG fallback for iOS/Android)
    let manifest_json_min = format!(
        r##"{{"name":"RadioServer","short_name":"RadioServer","description":"RadioServer by Mandarin — WebSDR Receiver for RTL-SDR Blog V3 & V4","start_url":"/","display":"standalone","background_color":"#050507","theme_color":"#09090d","icons":[{{"src":"/logo.svg?v={sv}","sizes":"any","type":"image/svg+xml","purpose":"any"}},{{"src":"/icon.png?v={pv}","sizes":"256x256","type":"image/png","purpose":"any"}}]}}"##,
        sv = logo_svg_ver,
        pv = logo_png_ver,
    );

    // 5. Inject versioned CSS, JS, manifest & logo URLs into index.html (permanent cache-busting!)
    let index_raw = fs::read_to_string("src/web/static/index.html")
        .expect("read index.html")
        .replace("\"/style.css\"", &format!("\"/style.css?v={}\"", css_ver))
        .replace("\"/app.js\"", &format!("\"/app.js?v={}\"", app_ver))
        .replace("\"/logo.svg\"", &format!("\"/logo.svg?v={}\"", logo_svg_ver))
        .replace("'/logo.png'", &format!("'/logo.png?v={}'", logo_png_ver))
        .replace("\"/icon.png\"", &format!("\"/icon.png?v={}\"", logo_png_ver));
    let index_min = minify_html(&index_raw);

    let built = [
        ("INDEX_HTML", "index.min.html", index_min),
        ("STYLE_CSS", "style.min.css", css_min),
        ("APP_JS", "app.min.js", app_min),
        ("WORKLET_JS", "audio-worklet.min.js", worklet_min),
        ("MANIFEST_JSON", "manifest.min.json", manifest_json_min),
        ("LOGO_SVG", "logo.min.svg", logo_svg_min),
    ];

    for (const_prefix, dst_name, minified) in &built {
        let min_bytes = minified.as_bytes();
        let gz_bytes = gzip_best(min_bytes);
        let br_bytes = brotli_best(min_bytes);
        let etag = fnv1a_etag(min_bytes);

        fs::write(out_path.join(dst_name), min_bytes).expect("write minified asset");
        fs::write(out_path.join(format!("{}.gz", dst_name)), &gz_bytes).expect("write gz asset");
        fs::write(out_path.join(format!("{}.br", dst_name)), &br_bytes).expect("write br asset");

        manifest_rs.push_str(&format!(
            "pub const {p}_RAW: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{f}\"));\n\
             pub const {p}_GZ: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{f}.gz\"));\n\
             pub const {p}_BR: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{f}.br\"));\n\
             pub const {p}_ETAG: &str = \"{etag}\";\n",
            p = const_prefix,
            f = dst_name,
            etag = etag,
        ));
    }

    manifest_rs.push_str(&format!(
        "pub const INDEX_PRELOAD_LINK: &str = \"</style.css?v={cv}>; rel=preload; as=style, </app.js?v={av}>; rel=preload; as=script, </logo.svg?v={sv}>; rel=preload; as=image\";\n",
        cv = css_ver,
        av = app_ver,
        sv = logo_svg_ver,
    ));

    fs::write(out_path.join("web_assets.rs"), manifest_rs).expect("write web_assets.rs");
}

fn gzip_best(data: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::with_capacity(data.len() / 3), Compression::best());
    enc.write_all(data).expect("gzip write");
    enc.finish().expect("gzip finish")
}

fn brotli_best(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 4);
    {
        // Quality 9 gives near-optimal Brotli compression (~22% smaller than gzip) with fast builds
        let mut writer = brotli::CompressorWriter::new(&mut out, 4096, 9, 22);
        writer.write_all(data).expect("brotli write");
        writer.flush().expect("brotli flush");
    }
    out
}

fn fnv1a_hash(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn fnv1a_short_ver(data: &[u8]) -> String {
    format!("{:08x}", (fnv1a_hash(data) & 0xffff_ffff) as u32)
}

fn fnv1a_etag(data: &[u8]) -> String {
    format!("\\\"rs-{:016x}\\\"", fnv1a_hash(data))
}

/// Safe SVG optimizer: strips XML declaration, DOCTYPE, comments, <metadata>, CDATA wrappers,
/// redundant editor attributes, zero-length `l0 0` path moves, and extra whitespace.
fn optimize_svg(input: &str) -> String {
    let mut s = input.to_string();
    // Strip <?xml ... ?>
    while let Some(a) = s.find("<?xml") {
        if let Some(b) = s[a..].find("?>") {
            s.replace_range(a..a + b + 2, "");
        } else {
            break;
        }
    }
    // Strip <!DOCTYPE ...>
    while let Some(a) = s.find("<!DOCTYPE") {
        if let Some(b) = s[a..].find('>') {
            s.replace_range(a..a + b + 1, "");
        } else {
            break;
        }
    }
    // Strip <!-- ... -->
    while let Some(a) = s.find("<!--") {
        if let Some(b) = s[a + 4..].find("-->") {
            s.replace_range(a..a + 4 + b + 3, "");
        } else {
            break;
        }
    }
    // Strip <metadata .../> and <metadata>...</metadata>
    while let Some(a) = s.find("<metadata") {
        if let Some(end_close) = s[a..].find("</metadata>") {
            s.replace_range(a..a + end_close + 11, "");
        } else if let Some(self_end) = s[a..].find("/>") {
            s.replace_range(a..a + self_end + 2, "");
        } else {
            break;
        }
    }
    // Unwrap <![CDATA[ ... ]]>
    s = s.replace("<![CDATA[", "").replace("]]>", "");
    // Remove redundant editor boilerplate and zero-length relative line commands
    s = s
        .replace(" xml:space=\"preserve\"", "")
        .replace(" xmlns:xlink=\"http://www.w3.org/1999/xlink\"", "")
        .replace(" version=\"1.1\"", "");
    while s.contains("l0 0 0 0") {
        s = s.replace("l0 0 0 0", "l0 0");
    }
    s = s.replace("l0 0", "");

    // Collapse whitespace between tags and trim lines
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    let mut in_quote: Option<char> = None;
    for c in s.chars() {
        if let Some(q) = in_quote {
            out.push(c);
            if c == q {
                in_quote = None;
            }
            continue;
        }
        if c == '"' || c == '\'' {
            if prev_ws && !out.ends_with('=') && !out.ends_with('>') {
                out.push(' ');
            }
            in_quote = Some(c);
            out.push(c);
            prev_ws = false;
            continue;
        }
        if c.is_ascii_whitespace() {
            prev_ws = true;
            continue;
        }
        if c == '<' {
            prev_ws = false;
            out.push(c);
            continue;
        }
        if prev_ws && !out.is_empty() && !out.ends_with('>') && !out.ends_with('<') {
            out.push(' ');
        }
        prev_ws = false;
        out.push(c);
    }
    out.trim().to_string()
}

/// Safe CSS minifier: removes /* comments */, collapses whitespace, trims punctuation spaces
/// while preserving string literals and arithmetic spacing inside calc()/clamp()/min()/max().
fn minify_css(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut no_comments = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_str: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_str {
            no_comments.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                no_comments.push(bytes[i]);
            } else if b == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_str = Some(b);
            no_comments.push(b);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        no_comments.push(b);
        i += 1;
    }

    let clean = String::from_utf8_lossy(&no_comments);
    let mut out = String::with_capacity(clean.len());
    let chars: Vec<char> = clean.chars().collect();
    let mut j = 0;
    let mut quote: Option<char> = None;
    let mut paren_depth: usize = 0;
    let mut prev_space = false;

    while j < chars.len() {
        let c = chars[j];
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' && j + 1 < chars.len() {
                j += 1;
                out.push(chars[j]);
            } else if c == q {
                quote = None;
            }
            j += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            out.push(c);
            prev_space = false;
            j += 1;
            continue;
        }
        if c == '(' {
            paren_depth += 1;
            out.push(c);
            prev_space = false;
            j += 1;
            continue;
        }
        if c == ')' {
            paren_depth = paren_depth.saturating_sub(1);
            if out.ends_with(' ') {
                out.pop();
            }
            out.push(c);
            prev_space = false;
            j += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            prev_space = true;
            j += 1;
            continue;
        }
        let is_tight_punct = matches!(c, '{' | '}' | ';' | ',' | '>' | '~')
            || (c == ':' && paren_depth == 0);
        if is_tight_punct {
            if c == '}' && out.ends_with(';') {
                out.pop();
            }
            out.push(c);
            prev_space = false;
            j += 1;
            continue;
        }
        if prev_space && !out.is_empty() {
            let last = out.chars().last().unwrap_or(' ');
            let skip_after = matches!(last, '{' | '}' | ';' | ',' | '>' | '~' | '(')
                || (last == ':' && paren_depth == 0);
            if !skip_after {
                out.push(' ');
            }
        }
        out.push(c);
        prev_space = false;
        j += 1;
    }
    out
}

/// Safe HTML minifier: strips <!-- comments --> and collapses leading/inter-tag whitespace
/// while keeping <pre>, <textarea>, <script>, and <style> intact.
fn minify_html(input: &str) -> String {
    let mut no_comments = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<!--") {
        no_comments.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        if let Some(end) = after.find("-->") {
            rest = &after[end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    no_comments.push_str(rest);

    let mut out = String::with_capacity(no_comments.len());
    let mut in_pre = false;
    for line in no_comments.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("<pre") || lower.contains("<textarea") {
            in_pre = true;
        }
        if in_pre {
            out.push_str(line);
            out.push('\n');
            if lower.contains("</pre>") || lower.contains("</textarea>") {
                in_pre = false;
            }
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() && !out.ends_with('>') && !trimmed.starts_with('<') {
            out.push(' ');
        }
        out.push_str(trimmed);
    }
    out
}

/// 100% ASI-safe JS whitespace & comment reducer:
/// - Preserves single/double/template strings, regex literals, and newlines (zero ASI breakage!)
/// - Strips full-line `//` comments, `/* ... */` block comments outside strings, leading indentation, and blank lines.
fn minify_js(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_block_comment = false;
    let mut in_template = false;

    for raw_line in input.lines() {
        if in_template {
            let mut escaped = false;
            for ch in raw_line.chars() {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '`' {
                    in_template = false;
                }
            }
            out.push_str(raw_line);
            out.push('\n');
            continue;
        }

        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if in_block_comment {
            if let Some(end) = trimmed.find("*/") {
                in_block_comment = false;
                let rem = trimmed[end + 2..].trim();
                if !rem.is_empty() && !rem.starts_with("//") {
                    out.push_str(rem);
                    out.push('\n');
                }
            }
            continue;
        }
        if trimmed.starts_with("//") {
            continue;
        }
        if trimmed.starts_with("/*") {
            if let Some(end) = trimmed[2..].find("*/") {
                let rem = trimmed[end + 4..].trim();
                if !rem.is_empty() && !rem.starts_with("//") {
                    out.push_str(rem);
                    out.push('\n');
                }
            } else {
                in_block_comment = true;
            }
            continue;
        }

        // Track whether this line opens a multiline template literal
        let mut q: Option<char> = None;
        let mut esc = false;
        let chars: Vec<char> = trimmed.chars().collect();
        let mut k = 0;
        while k < chars.len() {
            let c = chars[k];
            if esc {
                esc = false;
                k += 1;
                continue;
            }
            if let Some(qc) = q {
                if c == '\\' {
                    esc = true;
                } else if c == qc {
                    q = None;
                }
                k += 1;
                continue;
            }
            if c == '\'' || c == '"' || c == '`' {
                q = Some(c);
                k += 1;
                continue;
            }
            if c == '/' && k + 1 < chars.len() && chars[k + 1] == '/' {
                break;
            }
            k += 1;
        }
        if q == Some('`') {
            in_template = true;
        }

        out.push_str(trimmed);
        out.push('\n');
    }
    out
}
