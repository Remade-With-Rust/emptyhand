//! Text into markup, for the page: the model's Markdown, language-aware code, and diffs. A port of Freehand's
//! `web/md.js` (v0.1.5). Everything is escaped first and only then given the few tags below, so nothing the model (or
//! a file) writes becomes markup of its own; web links are http(s), and local links are buttons whose paths are
//! checked by the server. Unlike upstream, a web link's icon is never fetched from a favicon service: a code host gets
//! its own mark, anything else the local globe (the plan's "no third-party calls").
//! Math (`$...$`, `\[...\]`) is shown as the text it is: the TeX renderer is not ported.

use crate::re::Re;

pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn glyph_path(name: &str) -> &'static str {
    match name {
        "copy" => "M9 9h10v10H9zM5 15V5h10",
        "wrap" => "M4 6h16M4 11h12a4 4 0 0 1 0 8h-4m3-3-3 3 3 3M4 16h3",
        "text" => "M7 3h7l4 4v14H7zM14 3v4h4M10 12h5M10 16h5",
        "markdown" => "M3 5h18v14H3zM6 15V9l3 3 3-3v6M17 9v6m-2-2 2 2 2-2",
        "code" => "m8 7-5 5 5 5m8-10 5 5-5 5M14 4l-4 16",
        "json" => "M9 4H7v6l-3 2 3 2v6h2M15 4h2v6l3 2-3 2v6h-2",
        "image" => "M3 4h18v16H3zM3 17l6-6 4 4 3-3 5 5M16 8h.01",
        "pdf" => "M7 3h7l4 4v14H7zM14 3v4h4M10 17v-6h2a2 2 0 0 1 0 4h-2",
        "spreadsheet" => "M4 3h16v18H4zM4 9h16M4 15h16M10 3v18",
        "archive" => "M4 4h16v5H4zM5 9v11h14V9M10 13h4",
        "globe" => "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM3 12h18M12 3c2.5 2.6 3.5 5.6 3.5 9s-1 6.4-3.5 9c-2.5-2.6-3.5-5.6-3.5-9s1-6.4 3.5-9",
        _ => "M7 3h7l4 4v14H7zM14 3v4h4",
    }
}

pub fn glyph(name: &str, cls: &str) -> String {
    format!("<svg class=\"{cls}\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"{}\"></path></svg>", glyph_path(name))
}

fn legacy_kind(ext: &str) -> &'static str {
    match ext {
        "md" | "markdown" => "markdown",
        "txt" | "log" | "csv" | "tsv" | "rst" => "text",
        "json" | "jsonl" => "json",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "heic" => "image",
        "xls" | "xlsx" | "xlsb" | "ods" | "numbers" => "spreadsheet",
        "pdf" => "pdf",
        "zip" | "gz" | "tar" | "7z" | "rar" | "bz2" | "xz" => "archive",
        "js" | "ts" | "jsx" | "tsx" | "py" | "rb" | "rs" | "go" | "sh" | "c" | "h" | "cpp" | "java" | "swift" | "css" | "html" | "xml" | "sql"
        | "yml" | "yaml" | "toml" | "tex" | "latex" | "sty" | "cls" | "bib" => "code",
        _ => "file",
    }
}

thread_local! {
    static ICONS: serde_json::Value = serde_json::from_str(include_str!("file-icons.json")).unwrap_or_default();
}

/// The coloured icon of a file, chosen as Pierre's file tree chooses: the whole name, then the longest extension
/// ("test.ts" before "ts"). `type-<kind>` stays for the places styled by the broad kind.
pub fn file_icon(path: &str) -> String {
    let name = path.split(['?', '#']).next().unwrap_or("").trim_end_matches(['/', '\\']);
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    let kind = legacy_kind(&ext);
    ICONS.with(|icons| {
        let lookup = |table: &str, key: &str| icons.get(table).and_then(|t| t.get(key)).and_then(|v| v.as_str()).map(String::from);
        let parts: Vec<&str> = name.split('.').collect();
        let mut token = lookup("names", &name.to_lowercase()).or_else(|| lookup("exts", name));
        let mut i = 1;
        while token.is_none() && i < parts.len() {
            let tail = parts[i..].join(".");
            token = lookup("exts", &tail).or_else(|| lookup("exts", &tail.to_lowercase()));
            i += 1;
        }
        let token = token.filter(|t| icons.get("symbols").and_then(|s| s.get(t)).is_some()).unwrap_or_else(|| "default".into());
        match icons.get("symbols").and_then(|s| s.get(&token)).and_then(|v| v.as_str()) {
            Some(symbol) => format!("<svg class=\"i file-type type-{kind} fi-{token}\" viewBox=\"0 0 16 16\" aria-hidden=\"true\">{symbol}</svg>"),
            None => glyph(kind, &format!("i file-type type-{kind}")),
        }
    })
}

const PRIVATE_SUFFIXES: &[&str] = &["localhost", "local", "localdomain", "home.arpa", "arpa", "ts.net", "alt", "corp", "example", "home",
                                    "internal", "intranet", "invalid", "lan", "onion", "private", "test"];

fn public_host(href: &str) -> Option<String> {
    let m = Re::icase(r"^https?://(?:[^/?#@]*@)?(\[[^\]]*\]|[^/?#:]*)").find(href)?;
    let host = m.g(1).to_lowercase().trim_end_matches('.').to_string();
    if !host.contains('.') || host.contains(':') || host.contains("..") || host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    if !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return None;
    }
    let last = host.rsplit('.').next().unwrap_or("");
    if last.chars().all(|c| c.is_ascii_digit()) || last.starts_with("0x") {
        return None;
    }
    if PRIVATE_SUFFIXES.iter().any(|t| host == *t || host.ends_with(&format!(".{t}"))) {
        return None;
    }
    if host.split('.').any(|l| matches!(l, "corp" | "internal" | "intranet")) {
        return None;
    }
    Some(host)
}

const GITHUB: &str = "M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12";
const GITLAB: &str = "m23.6004 9.5927-.0337-.0862L20.3.9814a.851.851 0 0 0-.3362-.405.8748.8748 0 0 0-.9997.0539.8748.8748 0 0 0-.29.4399l-2.2055 6.748H7.5375l-2.2057-6.748a.8573.8573 0 0 0-.29-.4412.8748.8748 0 0 0-.9997-.0537.8585.8585 0 0 0-.3362.4049L.4332 9.5015l-.0325.0862a6.0657 6.0657 0 0 0 2.0119 7.0105l.0113.0087.03.0213 4.976 3.7264 2.462 1.8633 1.4995 1.1321a1.0085 1.0085 0 0 0 1.2197 0l1.4995-1.1321 2.4619-1.8633 5.006-3.7489.0125-.01a6.0682 6.0682 0 0 0 2.0094-7.003z";

fn web_icon(href: &str) -> String {
    let host = public_host(href);
    let brand = host.as_deref().and_then(|h| {
        [("github.com", "github"), ("githubusercontent.com", "github"), ("ghe.com", "github"), ("gitlab.com", "gitlab")].iter()
            .find(|(b, _)| h == *b || h.ends_with(&format!(".{b}"))).map(|(_, n)| *n)
    });
    match brand {
        Some(b) => format!("<svg class=\"web-icon brand-{b}\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path fill=\"currentColor\" d=\"{}\"></path></svg>",
                           if b == "github" { GITHUB } else { GITLAB }),
        None => glyph("globe", "i web-icon"),
    }
}

/// The icon and the first character share a line: an icon alone at a line's end is no link.
fn web_link(href: &str, text: &str) -> String {
    let first = Re::new(r"^(?:https?://|&[#\w]+;|[^<&\x00-\x03\s])").find(text).map(|m| m.all().to_string()).unwrap_or_default();
    format!("<a class=\"web-link\" href=\"{href}\" target=\"_blank\" rel=\"noopener noreferrer\" title=\"{href}\"><span class=\"web-lead\">{}{first}</span>{}</a>",
            web_icon(href), &text[first.len()..])
}

// ---- code ----------------------------------------------------------------------------------------------------------- //

fn alias(lang: &str) -> &str {
    match lang {
        "py" | "python3" => "python",
        "js" | "node" | "nodejs" | "jsx" => "javascript",
        "ts" | "tsx" => "typescript",
        "sh" | "shell" | "zsh" => "bash",
        "yml" => "yaml",
        "tex" => "latex",
        "bib" => "bibtex",
        "rb" => "ruby",
        "rs" => "rust",
        "golang" => "go",
        "cxx" | "c++" | "cc" => "cpp",
        "h" => "c",
        "cs" | "c#" => "csharp",
        "kt" => "kotlin",
        "html" | "xml" | "svg" => "markup",
        "scss" => "css",
        "makefile" => "make",
        "docker" => "dockerfile",
        "conf" => "ini",
        "rscript" => "r",
        other => other,
    }
}

fn words(lang: &str) -> Option<String> {
    let js = "async await break case catch class const continue debugger default delete do else export extends finally for from function get if import in instanceof let new of return set static super switch this throw try typeof var void while with yield true false null undefined";
    let c = "auto break case char const continue default do double else enum extern float for goto if inline int long register restrict return short signed sizeof static struct switch typedef union unsigned void volatile while";
    let w = match lang {
        "python" => "and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield True False None".into(),
        "javascript" => js.into(),
        "typescript" => format!("abstract any as asserts boolean constructor declare enum implements infer interface is keyof module namespace never number override private protected public readonly require satisfies string symbol type unknown using {js}"),
        "bash" => "if then else elif fi for while until do done in case esac function select time coproc declare local export readonly return break continue source alias unalias unset set shift trap eval exec".into(),
        "c" => c.into(),
        "cpp" => format!("alignas alignof and asm bool catch class concept constexpr consteval constinit decltype delete explicit export false friend mutable namespace new noexcept not nullptr operator or private protected public requires static_assert template this thread_local throw true try typename using virtual wchar_t {c}"),
        "java" => "abstract assert boolean break byte case catch char class const continue default do double else enum extends final finally float for if implements import instanceof int interface long native new package private protected public record return sealed short static strictfp super switch synchronized this throw throws transient try var void volatile while true false null".into(),
        "csharp" => "abstract as async await base bool break byte case catch char checked class const continue decimal default delegate do double else enum event explicit extern false finally fixed float for foreach get if implicit in int interface internal is lock long namespace new null object operator out override params private protected public readonly record ref return sbyte sealed set short sizeof stackalloc static string struct switch this throw true try typeof uint ulong unchecked unsafe ushort using var virtual void volatile while yield".into(),
        "go" => "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var true false nil iota".into(),
        "rust" => "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while".into(),
        "ruby" => "alias and begin break case class def defined do else elsif end ensure false for if in module next nil not or redo rescue retry return self super then true undef unless until when while yield".into(),
        "swift" => "actor any as associatedtype async await break case catch class continue default defer deinit do else enum extension fallthrough false fileprivate for func guard if import in init inout internal is let nil open operator private protocol public repeat rethrows return self some static struct subscript super switch throw throws true try typealias var where while".into(),
        "kotlin" => "abstract actual annotation as break by catch class companion const constructor continue crossinline data delegate do dynamic else enum expect external false field final finally for fun get if import in infix init inline inner interface internal is lateinit noinline null object open operator out override package private protected public reified return sealed set super suspend tailrec this throw true try typealias val var when while".into(),
        "sql" => "select from where join inner left right outer full cross on as and or not null is in exists between like ilike union all distinct group by order having limit offset asc desc insert into values update set delete create alter drop table index view primary foreign key references constraint default case when then else end with recursive over partition returning true false begin commit rollback explain".into(),
        "lua" => "and break do else elseif end false for function goto if in local nil not or repeat return then true until while".into(),
        "r" => "if else repeat while function for in next break TRUE FALSE NULL NA NaN Inf".into(),
        "php" => "abstract and array as break callable case catch class clone const continue declare default die do echo else elseif empty endfor endforeach endif endwhile eval exit extends final finally fn for foreach function global goto if implements include instanceof interface isset list namespace new null or print private protected public require return static switch throw trait true false try unset use var while xor yield".into(),
        "dockerfile" => "FROM RUN CMD LABEL MAINTAINER EXPOSE ENV ADD COPY ENTRYPOINT VOLUME USER WORKDIR ARG ONBUILD STOPSIGNAL HEALTHCHECK SHELL".into(),
        "make" => "include ifdef ifndef ifeq ifneq else endif define endef export unexport override private vpath".into(),
        "css" => String::new(),
        "json" | "jsonc" => "true false null".into(),
        "yaml" => "true false null yes no on off".into(),
        "toml" | "ini" => "true false".into(),
        _ => return None,
    };
    Some(w)
}

fn tint(kind: &str, text: &str) -> String {
    if kind.is_empty() { esc(text) } else { format!("<span class=\"t-{kind}\">{}</span>", esc(text)) }
}

enum Rule {
    Plain(&'static str, Re),
    Words(Re),
    Latex(Re),
}

fn rules(lang: &str) -> Vec<Rule> {
    let mut r = Vec::new();
    let add = |r: &mut Vec<Rule>, kind: &'static str, p: &str| r.push(Rule::Plain(kind, Re::new(&format!(r"\G(?:{p})"))));
    let addi = |r: &mut Vec<Rule>, kind: &'static str, p: &str| r.push(Rule::Plain(kind, Re::icase(&format!(r"\G(?:{p})"))));
    let string = r#""(?:\\[\s\S]|[^"\\\n])*(?:"|$)|'(?:\\[\s\S]|[^'\\\n])*(?:'|$)"#;
    let block = r"/\*[\s\S]*?(?:\*/|$)";
    if lang == "latex" {
        add(&mut r, "c", r"%[^\n]*");
        r.push(Rule::Latex(Re::new(r"\G(\\(?:label|ref|eqref|pageref|autoref|cite[a-zA-Z]*|begin|end))\{([^{}\n]*)\}")));
        add(&mut r, "k", r"\\(?:[A-Za-z@]+\*?|[^\n])");
        add(&mut r, "p", r"\$\$?|[{}\[\]_^&~]");
        add(&mut r, "", r"[^\\%${}\[\]_^&~]+");
    } else if lang == "bibtex" {
        add(&mut r, "c", r"%[^\n]*");
        add(&mut r, "k", r"@[A-Za-z]+");
        add(&mut r, "a", r"[\w-]+(?=\s*=)");
        add(&mut r, "s", string);
        add(&mut r, "p", r"[{}=,]");
    } else if lang == "markup" {
        add(&mut r, "c", r"<!--[\s\S]*?(?:-->|$)");
        addi(&mut r, "k", r"<!DOCTYPE[^>]*>|</?[\w:.-]+");
        add(&mut r, "a", r"[\w:.-]+(?=\s*=)");
        add(&mut r, "s", string);
        addi(&mut r, "n", r"&(?:#\d+|#x[\da-f]+|[a-z]+);");
        add(&mut r, "p", r"/?>");
        add(&mut r, "", r#"[^<&>"'\s]+"#);
    } else {
        if ["python", "bash", "ruby", "r", "yaml", "toml", "ini", "make", "dockerfile"].contains(&lang) {
            add(&mut r, "c", r"#[^\n]*");
        } else if lang == "sql" {
            add(&mut r, "c", r"--[^\n]*|/\*[\s\S]*?(?:\*/|$)");
        } else if lang == "lua" {
            add(&mut r, "c", r"--\[\[[\s\S]*?(?:\]\]|$)|--[^\n]*");
        } else if lang != "json" && lang != "css" {
            add(&mut r, "c", r"//[^\n]*|/\*[\s\S]*?(?:\*/|$)");
        }
        if lang == "css" {
            add(&mut r, "c", block);
        }
        if lang == "python" {
            addi(&mut r, "s", r#"(?:[rubf]{1,2})?(?:"""[\s\S]*?(?:"""|$)|'''[\s\S]*?(?:'''|$))"#);
            addi(&mut r, "s", r#"[rubf]{1,2}(?:"(?:\\.|[^"\\\n])*(?:"|$)|'(?:\\.|[^'\\\n])*(?:'|$))"#);
            add(&mut r, "a", r"@[\w.]+");
        }
        if ["javascript", "typescript", "bash", "go"].contains(&lang) {
            add(&mut r, "s", r"`(?:\\[\s\S]|[^`\\])*(?:`|$)");
        }
        if lang == "toml" {
            add(&mut r, "s", r#""""[\s\S]*?(?:"""|$)|'''[\s\S]*?(?:'''|$)"#);
        }
        if lang == "lua" {
            add(&mut r, "s", r"\[\[[\s\S]*?(?:\]\]|$)");
        }
        if lang == "rust" {
            add(&mut r, "s", r##"r(#+)?"[\s\S]*?"\1"##);
        }
        if ["bash", "php", "make"].contains(&lang) {
            add(&mut r, "a", r"\$(?:\{[^}\n]*\}|\([^)\n]*\)|[\w@#?$*!-]+)");
        }
        if ["c", "cpp"].contains(&lang) {
            add(&mut r, "k", r"#[ \t]*[a-z]+");
        }
        if lang == "json" || lang == "jsonc" {
            add(&mut r, "a", r#""(?:\\.|[^"\\])*"(?=\s*:)"#);
        }
        if ["yaml", "toml", "ini"].contains(&lang) {
            add(&mut r, "a", r"[\w.-]+(?=\s*[:=])");
            if lang == "yaml" { add(&mut r, "a", r"[&*!][\w.-]+") } else { add(&mut r, "a", r"\[[^\]\n]+\]") }
        }
        if lang == "css" {
            add(&mut r, "a", r"--[\w-]+|[\w-]+(?=\s*:)");
            addi(&mut r, "n", r"#[\da-f]{3,8}\b");
            add(&mut r, "k", r"@[\w-]+|!important\b");
            addi(&mut r, "f", r"[.#][a-z_][\w-]*");
        }
        add(&mut r, "s", if lang == "sql" { r#"'(?:''|[^'])*(?:'|$)|"(?:""|[^"])*(?:"|$)"# } else { string });
    }
    if lang != "latex" && lang != "markup" {
        add(&mut r, "n", r"\b(?:0[xX][\da-fA-F_]+|0[bB][01_]+|0[oO][0-7_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?)\b");
        r.push(Rule::Words(Re::new(r"\G[A-Za-z_$][\w$]*")));
    }
    r
}

/// Code coloured by its language's lexical rules (escaped, with `<span class="t-…">` for each token kind).
pub fn highlight(code: &str, lang: &str) -> String {
    let lower = lang.to_lowercase();
    let lang = alias(&lower);
    let set = words(lang);
    if code.len() > 60000 || !(set.is_some() || ["latex", "bibtex", "markup"].contains(&lang)) {
        return esc(code);
    }
    let set: Vec<String> = set.unwrap_or_default().split(' ').filter(|w| !w.is_empty()).map(String::from).collect();
    let rules = rules(lang);
    let camel = Re::new(r"^[A-Z][A-Za-z\d]*[a-z][A-Za-z\d]*$");
    let call = Re::new(r"\G\s*\(");
    let mut out = String::new();
    let mut at = 0;
    while at < code.len() {
        let mut found = false;
        for rule in &rules {
            let (re, kind) = match rule {
                Rule::Plain(k, re) => (re, Some(*k)),
                Rule::Words(re) | Rule::Latex(re) => (re, None),
            };
            let Some(m) = re.sticky(code, at) else { continue };
            if m.range.is_empty() {
                continue;
            }
            let word = m.all();
            match (rule, kind) {
                (Rule::Plain(..), Some(k)) => out.push_str(&tint(k, word)),
                (Rule::Latex(_), _) => {
                    out.push_str(&tint("k", m.g(1)));
                    out.push_str(&tint("p", "{"));
                    out.push_str(&tint("a", m.g(2)));
                    out.push_str(&tint("p", "}"));
                }
                _ => {
                    let key = if ["sql", "yaml"].contains(&lang) { word.to_lowercase() } else { word.to_string() };
                    if set.contains(&key) {
                        out.push_str(&tint("k", word));
                    } else if ["json", "jsonc", "yaml", "toml", "ini", "bibtex"].contains(&lang) {
                        out.push_str(&esc(word));
                    } else if call.sticky(code, m.range.end).is_some() {
                        out.push_str(&tint("f", word));
                    } else if camel.test(word) {
                        out.push_str(&tint("t", word));
                    } else {
                        out.push_str(&esc(word));
                    }
                }
            }
            at = m.range.end;
            found = true;
            break;
        }
        if !found {
            let c = code[at..].chars().next().unwrap_or(' ');
            out.push_str(&esc(&c.to_string()));
            at += c.len_utf8();
        }
    }
    out
}

pub fn code_block(code: &str, lang: &str) -> String {
    format!("<div class=\"code\"><div class=\"code-bar\"><span>{}</span><span class=\"code-tools\"><button type=\"button\" data-wrap title=\"Wrap lines\" \
             aria-label=\"Wrap lines\" aria-pressed=\"false\">{}</button><button type=\"button\" data-copy title=\"Copy code\" aria-label=\"Copy code\">{}</button>\
             </span></div><pre><code>{}</code></pre></div>",
            esc(lang), glyph("wrap", "i"), glyph("copy", "i"), highlight(code, lang))
}

// ---- inline --------------------------------------------------------------------------------------------------------- //

fn bare_web_links(source: &str, link: &mut dyn FnMut(&str, &str) -> String) -> String {
    let address = Re::icase(r"(?<![\w/@.+-])https?://(?:(?!&(?:lt|gt|quot|#39);)[^\s<>\x00-\x03，。！？；：、“”‘’（）【】《》])+");
    address.replace_all(source, |m| {
        let whole = m.all();
        let mut href = whole.to_string();
        while let Some(last) = href.chars().last() {
            let open = match last { ')' => Some('('), ']' => Some('['), '}' => Some('{'), _ => None };
            if let Some(o) = open {
                if href.matches(last).count() <= href.matches(o).count() {
                    break;
                }
            } else if !".,;:!?*~".contains(last) || Re::new(r"&(?:amp|lt|gt|quot|#39);$").test(&href) {
                break;
            }
            href.pop();
        }
        if !Re::icase(r"^https?://.+$").test(&href) {
            return whole.to_string();
        }
        format!("{}{}", link(&href, &href), &whole[href.len()..])
    })
}

/// One line (or paragraph) of Markdown's inline syntax as markup.
pub fn inline(source: &str) -> String {
    let mut codes: Vec<String> = Vec::new();
    let cleaned: String = source.chars().filter(|c| (*c as u32) > 3).collect();
    let s = Re::new(r"`([^`\n]+)`").replace_all(&cleaned, |m| {
        codes.push(esc(m.g(1)));
        format!("\u{0}{}\u{0}", codes.len() - 1)
    });
    let s = esc(&s);
    let mut links: Vec<String> = Vec::new();
    let hold = |html: String, links: &mut Vec<String>| -> String {
        links.push(html);
        format!("\u{1}{}\u{1}", links.len() - 1)
    };
    // an image of the machine's own (a path) is shown, fetched through the session; one on the web stays a link
    let s = Re::new(r"!\[([^\]\n]*)\]\(([^\s)]+)\)").replace_all(&s, |m| {
        let (alt, src) = (m.g(1), m.g(2));
        let html = if Re::new(r"^https?://").test(src) { web_link(src, if alt.is_empty() { src } else { alt }) }
                   else { format!("<img class=\"md-img\" alt=\"{alt}\" data-path=\"{src}\">") };
        hold(html, &mut links)
    });
    // an address may hold parentheses of its own (Wikipedia's do): a pair inside it is part of it
    let destination = Re::new(r"\[([^\]\n]+)\]\([ \t]*(&lt;[^\n]*?&gt;|(?:[^\s()\x00-\x03]|\([^\s()\x00-\x03]*\))+)(?:\s+&quot;[^\n]*?&quot;)?[ \t]*\)");
    let s = destination.replace_all(&s, |m| {
        let (text, raw) = (m.g(1), m.g(2));
        let href = if raw.starts_with("&lt;") { raw[4..raw.len().saturating_sub(4)].to_string() } else { raw.to_string() };
        if href.is_empty() || href.chars().any(|c| (c as u32) <= 3) {
            return m.all().to_string();
        }
        if Re::icase(r"^https?://").test(&href) {
            return hold(web_link(&href, text), &mut links);
        }
        if Re::icase(r"^(?:[a-z][a-z0-9+.-]*:|[?#]|//|\\)").test(&href) && !Re::icase(r"^file://").test(&href) && !Re::icase(r"^[a-z]:[/\\]").test(&href) {
            return m.all().to_string();
        }
        hold(format!("<span class=\"file-link\"><button type=\"button\" class=\"file-open\" data-file=\"{href}\" title=\"Preview {href}\">{}{text}</button>\
                      <button type=\"button\" class=\"file-more\" data-file=\"{href}\" aria-label=\"File actions: {href}\" title=\"File actions\" aria-haspopup=\"menu\">⋯</button></span>",
                     file_icon(&href)), &mut links)
    });
    let s = Re::icase(r"&lt;(https?://(?:(?!&(?:lt|gt);)[^\s\x00-\x03])+)&gt;").replace_all(&s, |m| hold(web_link(m.g(1), m.g(1)), &mut links));
    let mut link = |href: &str, text: &str| hold(web_link(href, text), &mut links);
    let s = bare_web_links(&s, &mut link);
    let s = Re::new(r"\*\*([^*\n]+)\*\*").replace_all(&s, |m| format!("<strong>{}</strong>", m.g(1)));
    let s = Re::new(r"(^|[^_\w])__([^_\n]+)__(?![_\w])").replace_all(&s, |m| format!("{}<strong>{}</strong>", m.g(1), m.g(2)));
    let s = Re::new(r"(^|[^*\w])\*([^*\s][^*\n]*)\*(?![*\w])").replace_all(&s, |m| format!("{}<em>{}</em>", m.g(1), m.g(2)));
    let s = Re::new(r"(^|[^_\w])_([^_\s][^_\n]*)_(?![_\w])").replace_all(&s, |m| format!("{}<em>{}</em>", m.g(1), m.g(2)));
    let s = Re::new(r"~~([^~\n]+)~~").replace_all(&s, |m| format!("<del>{}</del>", m.g(1)));
    let s = s.replace('\n', "<br>");
    let s = Re::new(r"\x01(\d+)\x01").replace_all(&s, |m| links.get(m.g(1).parse::<usize>().unwrap_or(0)).cloned().unwrap_or_default());
    Re::new(r"\x00(\d+)\x00").replace_all(&s, |m| format!("<code>{}</code>", codes.get(m.g(1).parse::<usize>().unwrap_or(0)).cloned().unwrap_or_default()))
}

fn cells(row: &str) -> Vec<String> {
    let t = row.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = if t.ends_with('|') && !t.ends_with("\\|") { &t[..t.len() - 1] } else { t };
    let (mut out, mut cell, mut code) = (Vec::new(), String::new(), false);
    for ch in t.chars() {
        if ch == '`' {
            code = !code;
        }
        if ch != '|' {
            cell.push(ch);
        } else if cell.ends_with('\\') {
            cell.pop();
            cell.push('|');
        } else if code {
            cell.push(ch);
        } else {
            out.push(cell.trim().to_string());
            cell.clear();
        }
    }
    out.push(cell.trim().to_string());
    out
}

/// The model's Markdown as markup.
pub fn markdown(source: &str) -> String {
    let normal = source.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normal.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let flush = |para: &mut Vec<String>, out: &mut Vec<String>| {
        if !para.is_empty() {
            out.push(format!("<p>{}</p>", inline(&para.join("\n"))));
            para.clear();
        }
    };
    let fence_re = Re::new(r"^\s*(```+|~~~+)\s*([\w+#.-]*)");
    let heading = Re::new(r"^#{1,6}\s");
    let rule = Re::new(r"^\s*([-*_])(\s*\1){2,}\s*$");
    let table_row = Re::new(r"^\s*\|.*\|\s*$");
    let table_sep = Re::new(r"^\s*\|?[\s:|-]*-[\s:|-]*\|?\s*$");
    let list_start = Re::new(r"^\s*([-*+]|\d+[.)])\s+");
    let item_re = Re::new(r"^(\s*)([-*+]|\d+[.)])\s+(.*)$");
    let quote_re = Re::new(r"^\s*>");
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(f) = fence_re.find(line) {
            flush(&mut para, &mut out);
            let (mark, lang) = (f.g(1).to_string(), f.g(2).to_string());
            let mut body = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with(&mark) {
                body.push(lines[i]);
                i += 1;
            }
            out.push(code_block(&body.join("\n"), &lang));
        } else if heading.test(line) {
            flush(&mut para, &mut out);
            let n = line.chars().take_while(|c| *c == '#').count();
            let text = Re::new(r"^#+\s+").replace_all(line, |_| String::new());
            let text = Re::new(r"\s+#+$").replace_all(&text, |_| String::new());
            out.push(format!("<h{n}>{}</h{n}>", inline(&text)));
        } else if rule.test(line) {
            flush(&mut para, &mut out);
            out.push("<hr>".into());
        } else if table_row.test(line) && table_sep.test(lines.get(i + 1).copied().unwrap_or("")) {
            flush(&mut para, &mut out);
            let head = cells(line);
            let mut rows = Vec::new();
            i += 2;
            while i < lines.len() && table_row.test(lines[i]) {
                rows.push(cells(lines[i]));
                i += 1;
            }
            i -= 1;
            let mut html = String::from("<div class=\"table\"><table><thead><tr>");
            for c in head {
                html.push_str(&format!("<th>{}</th>", inline(&c)));
            }
            html.push_str("</tr></thead><tbody>");
            for r in rows {
                html.push_str("<tr>");
                for c in r {
                    html.push_str(&format!("<td>{}</td>", inline(&c)));
                }
                html.push_str("</tr>");
            }
            html.push_str("</tbody></table></div>");
            out.push(html);
        } else if list_start.test(line) {
            flush(&mut para, &mut out);
            let mut stack: Vec<(usize, &str)> = Vec::new();
            let mut html = String::new();
            while i < lines.len() {
                let Some(item) = item_re.find(lines[i]) else {
                    if lines[i].trim().is_empty() {
                        let next = lines.get(i + 1).copied().unwrap_or("");
                        if !stack.is_empty() && (list_start.test(next) || Re::new(r"^\s{2,}\S").test(next)) {
                            i += 1;
                            continue;
                        }
                        break;
                    }
                    if !(lines[i].starts_with([' ', '\t']) && !stack.is_empty()) {
                        break;
                    }
                    if let Some(inner) = Re::new(r"^(\s*)(```+|~~~+)\s*([\w+#.-]*)").find(lines[i]) {
                        let (pad, mark, lang) = (inner.g(1).to_string(), inner.g(2).to_string(), inner.g(3).to_string());
                        let mut body = Vec::new();
                        i += 1;
                        while i < lines.len() && !lines[i].trim().starts_with(&mark) {
                            body.push(lines[i].strip_prefix(pad.as_str()).map(String::from).unwrap_or_else(|| lines[i].trim_start().to_string()));
                            i += 1;
                        }
                        html.push_str(&code_block(&body.join("\n"), &lang));
                        i += 1;
                        continue;
                    }
                    html.push_str("<br>");
                    html.push_str(&inline(lines[i].trim()));
                    i += 1;
                    continue;
                };
                let indent = item.g(1).len();
                let tag = if item.g(2).chars().any(|c| c.is_ascii_digit()) { "ol" } else { "ul" };
                while stack.last().is_some_and(|(n, _)| indent < *n) {
                    let (_, t) = stack.pop().expect("open list");
                    html.push_str(&format!("</li></{t}>"));
                }
                if stack.last().is_none_or(|(n, _)| indent > *n) {
                    stack.push((indent, tag));
                    let start = if tag == "ol" { item.g(2).trim_end_matches(['.', ')']).parse::<i64>().unwrap_or(1) } else { 1 };
                    html.push_str(&if start != 1 { format!("<ol start=\"{start}\">") } else { format!("<{tag}>") });
                } else {
                    html.push_str("</li>");
                }
                let text = item.g(3);
                match Re::new(r"^\[( |x|X)\]\s+(.*)$").find(text) {
                    Some(b) => html.push_str(&format!("<li class=\"task\"><span class=\"box{}\"></span>{}", if b.g(1) == " " { "" } else { " on" }, inline(b.g(2)))),
                    None => html.push_str(&format!("<li>{}", inline(text))),
                }
                i += 1;
            }
            while let Some((_, t)) = stack.pop() {
                html.push_str(&format!("</li></{t}>"));
            }
            out.push(html);
            continue;
        } else if quote_re.test(line) {
            flush(&mut para, &mut out);
            let mut quote = Vec::new();
            while i < lines.len() && quote_re.test(lines[i]) {
                quote.push(Re::new(r"^\s*>\s?").replace_all(lines[i], |_| String::new()));
                i += 1;
            }
            out.push(format!("<blockquote>{}</blockquote>", markdown(&quote.join("\n"))));
            continue;
        } else if line.trim().is_empty() {
            flush(&mut para, &mut out);
        } else {
            para.push(line.to_string());
        }
        i += 1;
    }
    flush(&mut para, &mut out);
    out.join("\n")
}

// ---- diffs ---------------------------------------------------------------------------------------------------------- //

fn lang_of(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let ext = name.rsplit('.').next().unwrap_or("");
    let pick = |k: &str| -> &'static str {
        match k {
            "py" => "py", "js" | "mjs" | "cjs" | "jsx" => "js", "ts" | "tsx" => "ts", "sh" | "bash" | "zsh" => "sh", "rb" => "rb", "go" => "go",
            "rs" => "rs", "java" => "java", "kt" => "kt", "c" | "h" => "c", "cc" | "cpp" | "hpp" => "cpp", "cs" => "cs", "swift" => "swift",
            "php" => "php", "yaml" | "yml" => "yaml", "toml" => "toml", "json" | "jsonl" => "json", "jsonc" => "jsonc", "css" | "scss" => "css",
            "sql" => "sql", "lua" => "lua", "r" => "r", "ini" => "ini", "dockerfile" => "dockerfile", "makefile" => "make",
            "tex" | "latex" | "sty" | "cls" => "latex", "bib" => "bibtex", "html" | "htm" => "html", "xml" | "svg" => "xml", _ => "",
        }
    };
    let whole = pick(&name);
    if whole.is_empty() { pick(ext) } else { whole }
}

/// A unified diff as one block per file, each line with its number (the new file's, or the old one's for a removed
/// line), marked as added, removed, a hunk header or context; `split` pairs removed and added lines side by side.
pub fn diff_html(patch: &str, split: bool) -> String {
    diff_html_with(patch, split, None)
}

/// The same, with each file's tools under it: Comment / feedback, and (`Some(true)`) Revert this file.
pub fn diff_html_with(patch: &str, split: bool, tools: Option<bool>) -> String {
    let mut files: Vec<(String, Vec<String>)> = Vec::new();
    let skip = Re::new(r"^(index |--- |\+\+\+ |new file|deleted file|old mode|new mode|similarity)");
    for line in patch.split('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let name = Re::new(r" b/(.*)$").find(line).map(|m| m.g(1).to_string()).unwrap_or_else(|| rest.to_string());
            files.push((name, Vec::new()));
        } else if let Some((_, rows)) = files.last_mut()
            && !skip.test(line) {
                rows.push(line.to_string());
            }
    }
    let cell = |row: Option<&(String, i64)>, lang: &str| -> String {
        let Some((line, num)) = row else { return "<div class=\"d-empty\"></div>".into() };
        let cls = if line.starts_with("@@") { "d-hunk" } else if line.starts_with('+') { "d-add" } else if line.starts_with('-') { "d-del" } else { "d-ctx" };
        if line.starts_with("Binary files") {
            return "<div class=\"d-note\">Binary file</div>".into();
        }
        let text = if cls == "d-hunk" { line.as_str() } else { line.get(1..).unwrap_or("") };
        let body = if cls == "d-hunk" || lang.is_empty() { esc(text) } else { highlight(text, lang) };
        let number = if cls == "d-hunk" { String::new() } else {
            format!("<span class=\"d-num\" data-line=\"{num}\" title=\"Comment on line {num}\" role=\"button\" tabindex=\"-1\">{num}</span>")
        };
        let sign = match cls { "d-add" => "+", "d-del" => "−", _ => "" };
        format!("<div class=\"{cls}\">{number}<span class=\"d-sign\">{sign}</span><span class=\"d-text\">{}</span></div>", if body.is_empty() { " ".into() } else { body })
    };
    let hunk = Re::new(r"^@@ -(\d+)(?:,\d+)? \+(\d+)");
    let mut out = String::new();
    for (path, mut rows) in files {
        let lang = lang_of(&path);
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        let (mut old_no, mut new_no) = (0i64, 0i64);
        let numbered: Vec<(String, i64)> = rows.iter().map(|line| {
            if let Some(h) = hunk.find(line) {
                old_no = h.g(1).parse().unwrap_or(0);
                new_no = h.g(2).parse().unwrap_or(0);
                return (line.clone(), 0);
            }
            let num = if line.starts_with('+') { new_no += 1; new_no - 1 }
                      else if line.starts_with('-') { old_no += 1; old_no - 1 }
                      else if line.starts_with(' ') { old_no += 1; new_no += 1; new_no - 1 } else { 0 };
            (line.clone(), num)
        }).collect();
        let mut html: Vec<String> = Vec::new();
        let mut i = 0;
        while i < numbered.len() {
            let line = &numbered[i].0;
            if !split {
                html.push(cell(Some(&numbered[i]), lang));
            } else if line.starts_with('+') || line.starts_with('-') {
                let (mut removed, mut added) = (Vec::new(), Vec::new());
                while i < numbered.len() && numbered[i].0.starts_with('-') { removed.push(&numbered[i]); i += 1; }
                while i < numbered.len() && numbered[i].0.starts_with('+') { added.push(&numbered[i]); i += 1; }
                for n in 0..removed.len().max(added.len()) {
                    html.push(format!("<div class=\"d-pair\">{}{}</div>", cell(removed.get(n).copied(), lang), cell(added.get(n).copied(), lang)));
                }
                continue;
            } else if line.starts_with(' ') {
                html.push(format!("<div class=\"d-pair\">{}{}</div>", cell(Some(&numbered[i]), lang), cell(Some(&numbered[i]), lang)));
            } else {
                html.push(cell(Some(&numbered[i]), lang));
            }
            i += 1;
        }
        let width = rows.iter().map(|l| l.chars().skip(1).map(|c| if (c as u32) > 255 { 2 } else { 1 }).sum::<usize>()).fold(12, usize::max) + 10;
        let tools_html = match tools {
            None => String::new(),
            Some(revert) => format!("<div class=\"d-tools\"><button type=\"button\" class=\"quiet review-feedback\" data-act=\"feedback\" data-path=\"{0}\">Comment / feedback</button>{1}</div>",
                                    esc(&path), if revert { format!("<button type=\"button\" class=\"quiet danger\" data-act=\"revert\" data-path=\"{}\">Revert this file…</button>", esc(&path)) } else { String::new() }),
        };
        out.push_str(&format!("<details class=\"d-file\" data-path=\"{}\" open><summary>{}{}</summary><div class=\"d-body{}\" style=\"--split-width:{width}ch\">{}</div>{tools_html}</details>",
                              esc(&path), file_icon(&path), esc(&path), if split { " split" } else { "" }, html.join("")));
    }
    out
}
