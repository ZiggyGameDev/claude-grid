//! Syntax highlighting shared by markdown code blocks and the app's own code views: guesses a
//! language for untagged code, maps tags and file extensions onto syntect's bundled syntaxes, and
//! colours text line by line.

use egui::Color32;
use std::ops::Range;
use std::sync::OnceLock;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

struct Assets {
    ps: SyntaxSet,
    theme: Theme,
}

fn assets() -> &'static Assets {
    static ASSETS: OnceLock<Assets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let mut cursor = std::io::Cursor::new(&include_bytes!("../../../assets/GridDark.tmTheme")[..]);
        let theme = ThemeSet::load_from_reader(&mut cursor)
            .unwrap_or_else(|_| ThemeSet::load_defaults().themes["base16-ocean.dark"].clone());
        Assets { ps: SyntaxSet::load_defaults_newlines(), theme }
    })
}

/// Maps a fence tag or file extension onto a token syntect's default syntaxes know, covering
/// languages it lacks with the nearest one it has.
pub fn normalize(lang: &str) -> String {
    let lang = lang.trim().split([',', ' ', '{']).next().unwrap_or_default().to_ascii_lowercase();
    let mapped = match lang.as_str() {
        "ts" | "tsx" | "typescript" | "jsx" | "mjs" | "cjs" | "javascript" | "node" => "js",
        "ps1" | "psm1" | "psd1" | "powershell" | "pwsh" | "ps" => "bash",
        "sh" | "shell" | "zsh" | "fish" | "console" | "shellsession" | "terminal" => "bash",
        "jsonc" | "json5" | "jsonl" | "ndjson" | "geojson" => "json",
        "yml" => "yaml",
        "vue" | "svelte" | "htm" | "xhtml" => "html",
        "svg" | "xaml" | "csproj" | "vcxproj" | "props" | "targets" | "plist" | "uproject" => "xml",
        "hlsl" | "glsl" | "usf" | "ush" | "shader" | "cginc" | "compute" | "frag" | "vert" | "wgsl" => "cpp",
        "vex" | "vfl" | "h" => "c",
        "cmd" => "bat",
        "py3" | "pyw" | "python3" | "pyi" => "python",
        "rs" => "rust",
        "kt" | "kts" => "java",
        "patch" => "diff",
        "csharp" | "c#" => "cs",
        "c++" => "cpp",
        "golang" => "go",
        _ => return lang,
    };
    mapped.to_string()
}

fn syntax_for(lang: &str) -> Option<&'static SyntaxReference> {
    let a = assets();
    let token = normalize(lang);
    if token.is_empty() || token == "text" || token == "txt" || token == "plain" {
        return None;
    }
    a.ps.find_syntax_by_token(&token)
}

/// The language token for a file path, from its extension or a well-known file name.
pub fn lang_for_path(path: &str) -> Option<String> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "makefile" | "gnumakefile" => return Some("makefile".into()),
        "dockerfile" | ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" => return Some("bash".into()),
        "cmakelists.txt" => return None,
        _ => {}
    }
    let ext = lower.rsplit_once('.').map(|(_, e)| e)?;
    syntax_for(ext).map(|_| ext.to_string())
}

/// Coloured spans for one line: byte range into the line, colour, and whether it's italic.
pub type Spans = Vec<(Range<usize>, Color32, bool)>;

/// Highlights consecutive lines of one language, carrying parser state between them so
/// multi-line strings and comments come out right.
pub struct LineHighlighter {
    h: HighlightLines<'static>,
}

impl LineHighlighter {
    /// `None` when the language is unknown or plain text.
    pub fn new(lang: &str) -> Option<Self> {
        let syntax = syntax_for(lang)?;
        Some(Self { h: HighlightLines::new(syntax, &assets().theme) })
    }

    /// For code with no language given: guesses one from the text.
    pub fn detect(text: &str) -> Option<Self> {
        Self::new(detect_lang(text)?)
    }

    /// Spans for `line` (without its line ending).
    pub fn line(&mut self, line: &str) -> Spans {
        let with_end = format!("{line}\n");
        let Ok(ranges) = self.h.highlight_line(&with_end, &assets().ps) else {
            return vec![(0..line.len(), Color32::from_gray(0xd0), false)];
        };
        let mut out = Vec::with_capacity(ranges.len());
        let mut at = 0;
        for (style, piece) in ranges {
            let end = (at + piece.len()).min(line.len());
            if end > at {
                let c = style.foreground;
                out.push((at..end, Color32::from_rgb(c.r, c.g, c.b), style.font_style.contains(FontStyle::ITALIC)));
            }
            at += piece.len();
        }
        out
    }
}

/// A stricter guess for command and tool output, which is mostly logs and prose: only formats that
/// can't be mistaken for those (JSON, diffs, markup), or text that is overwhelmingly one language.
pub fn detect_output_lang(text: &str) -> Option<&'static str> {
    let lang = detect_lang(text)?;
    match lang {
        "json" | "diff" | "xml" | "html" => Some(lang),
        "bash" | "powershell" | "yaml" | "sql" => None,
        _ => {
            // Code only if most non-blank lines look like it: no prose-y lines ending in '.'.
            let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).take(200).collect();
            let prose = lines.iter().filter(|l| l.ends_with('.') && l.contains(' ') && !l.contains('(')).count();
            (lines.len() >= 3 && prose * 5 < lines.len()).then_some(lang)
        }
    }
}

/// Guesses the language of an untagged code snippet, or `None` if it doesn't look like code.
pub fn detect_lang(text: &str) -> Option<&'static str> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let first = t.lines().next().unwrap_or_default();
    if let Some(bang) = first.strip_prefix("#!") {
        return Some(if bang.contains("python") {
            "python"
        } else if bang.contains("node") {
            "js"
        } else if bang.contains("ruby") {
            "ruby"
        } else if bang.contains("perl") {
            "perl"
        } else {
            "bash"
        });
    }
    let lower_start: String = t.chars().take(16).collect::<String>().to_ascii_lowercase();
    if lower_start.starts_with("<?xml") {
        return Some("xml");
    }
    if lower_start.starts_with("<!doctype html") || lower_start.starts_with("<html") {
        return Some("html");
    }
    let lines: Vec<&str> = t.lines().take(300).collect();
    if lines.iter().any(|l| l.starts_with("@@ -") || l.starts_with("diff --git"))
        || (lines.iter().any(|l| l.starts_with("--- ")) && lines.iter().any(|l| l.starts_with("+++ ")))
    {
        return Some("diff");
    }
    if (t.starts_with('{') && t.ends_with('}') && t.contains("\":")) || (t.starts_with('[') && t.ends_with(']') && (t.contains("\":") || t.contains("\","))) || (t.starts_with("[{") && t.ends_with("}]")) {
        return Some("json");
    }
    if t.starts_with('<') && t.ends_with('>') {
        return Some(if t.contains("<div") || t.contains("<span") || t.contains("<p>") || t.contains("<body") || t.contains("<script") { "html" } else { "xml" });
    }

    #[derive(Clone, Copy)]
    enum L {
        Rust,
        Python,
        Cpp,
        Cs,
        Js,
        Go,
        Sql,
        Bash,
        Ps,
        Yaml,
        Css,
        Lua,
    }
    const N: usize = 12;
    let mut score = [0i32; N];
    let mut add = |l: L, n: i32| score[l as usize] += n;
    let mut code_lines = 0;
    let mut yaml_lines = 0;

    const SHELL_CMDS: &[&str] = &[
        "cd", "ls", "git", "cargo", "npm", "npx", "pnpm", "yarn", "pip", "pip3", "python", "python3", "node", "echo", "export", "sudo",
        "apt", "apt-get", "brew", "curl", "wget", "mkdir", "rm", "mv", "cp", "cat", "grep", "rg", "sed", "awk", "find", "chmod", "chown",
        "docker", "kubectl", "make", "tar", "ssh", "scp", "source", "touch", "head", "tail", "gh", "rustup", "uv", "dotnet", "winget",
        "choco", "pwd", "which", "kill", "ps", "env", "unzip", "zip", "ln", "less", "code", "claude", "go", "deno", "bun", "pacman",
        "systemctl", "journalctl", "xargs", "tee", "sort", "uniq", "wc", "diff", "jq", "ffmpeg", "set", "alias", "unset", "conda",
        "rustc", "gcc", "g++", "clang", "cmake", "msbuild", "nvm", "poetry", "pytest", "ruff", "black", "eslint", "tsc", "vite",
    ];
    const PS_VERBS: &[&str] = &[
        "Get-", "Set-", "New-", "Remove-", "Write-", "Start-", "Stop-", "Test-", "Invoke-", "Select-", "Where-", "ForEach-", "Import-",
        "Export-", "Add-", "Out-", "Copy-", "Move-", "Rename-", "Clear-", "Restart-", "Join-", "Split-", "Resolve-", "Expand-", "Compress-",
        "Measure-", "Sort-", "Format-", "ConvertTo-", "ConvertFrom-", "Register-", "Enable-", "Disable-", "Install-", "Update-",
    ];

    for raw in &lines {
        let l = raw.trim();
        if l.is_empty() {
            continue;
        }
        code_lines += 1;
        let word = l.split_whitespace().next().unwrap_or_default();
        let has = |s: &str| l.contains(s);
        let ends = |s: &str| l.ends_with(s);
        let starts = |s: &str| l.starts_with(s);

        // Rust
        if starts("fn ") || starts("pub fn ") || starts("pub(crate) ") || starts("async fn ") || starts("impl ") || starts("impl<") || starts("#[derive") || starts("#![") || starts("mod ") && ends(";") || starts("pub struct ") || starts("pub enum ") || starts("macro_rules!") {
            add(L::Rust, 3);
        }
        if starts("use ") && has("::") && ends(";") || starts("let mut ") || has(".unwrap()") || has("println!(") || has("format!(") || has("vec![") || has("&mut ") || has("Option<") || has("Result<") || has("&self") || has("Some(") && has("=>") {
            add(L::Rust, 2);
        }
        if starts("let ") && ends(";") && !has("=>") {
            add(L::Rust, 1);
        }

        // Python
        if (starts("def ") || starts("async def ") || starts("class ") || starts("elif ") || starts("else:") || starts("try:") || starts("except") || starts("with ") || starts("for ") && has(" in ") || starts("if ") || starts("while ")) && ends(":") {
            add(L::Python, 3);
        }
        if starts("from ") && has(" import ") || starts("import ") && !has(" from ") && !ends(";") && !has("{") {
            add(L::Python, 3);
        }
        if has("self.") && !ends(";") || has("print(") && !ends(";") || has("__name__") || has("__init__") || has(" is None") || has(" is not None") || starts("@") && !has(" ") && !has("{") {
            add(L::Python, 1);
        }

        // C / C++
        if starts("#include") || starts("#pragma") || starts("#define ") || starts("#ifdef") || starts("#ifndef") || starts("#endif") || starts("template<") || starts("template <") {
            add(L::Cpp, 3);
        }
        if has("std::") || has("nullptr") || starts("UCLASS(") || starts("UPROPERTY(") || starts("UFUNCTION(") || starts("USTRUCT(") || has("GENERATED_BODY") || has("TObjectPtr<") || has("->") && ends(";") || starts("void ") && (ends(";") || ends("{") || ends(")")) || starts("auto ") && ends(";") || has("int main(") {
            add(L::Cpp, 2);
        }

        // C#
        if starts("using System") || starts("using UnityEngine") || starts("namespace ") || has("{ get; set; }") || has("{ get; }") || has("Console.Write") || starts("[SerializeField]") || has("MonoBehaviour") {
            add(L::Cs, 3);
        }
        if (starts("public ") || starts("private ") || starts("protected ") || starts("internal ")) && (has(" class ") || has(" void ") || has(" static ") || has(" override ") || has(" async Task")) {
            add(L::Cs, 1);
            add(L::Cpp, 1);
        }
        if starts("var ") && ends(";") {
            add(L::Cs, 1);
            add(L::Js, 1);
        }

        // JavaScript / TypeScript
        if (starts("const ") || starts("let ")) && has(" = ") || starts("function ") || starts("async function") || has("console.log") || has("console.error") || starts("import ") && has(" from ") || starts("export ") || has("require(") || has("document.") || has("window.") || has(" === ") || has(" !== ") || starts("interface ") && ends("{") || starts("type ") && has(" = ") {
            add(L::Js, 2);
        }
        if has(") => ") || has(") =>") && ends("{") || has("await ") && ends(";") {
            add(L::Js, 1);
        }

        // Go
        if starts("package ") && !ends(";") || starts("func ") || has(" := ") || has("fmt.") || starts("go func") || starts("defer ") {
            add(L::Go, 3);
        }

        // SQL
        let up = l.to_ascii_uppercase();
        if (up.starts_with("SELECT ") && (up.contains(" FROM ") || up == l)) || up.starts_with("INSERT INTO") || up.starts_with("CREATE TABLE") || up.starts_with("ALTER TABLE") || up.starts_with("DELETE FROM") || up.starts_with("CREATE INDEX") || up.starts_with("DROP TABLE") || up.starts_with("UPDATE ") && up.contains(" SET ") {
            add(L::Sql, 4);
        }
        if word == "FROM" || word == "WHERE" || word == "JOIN" || word == "LEFT" || word == "GROUP" || word == "ORDER" {
            add(L::Sql, 2);
        }

        // Shell
        let cmd = word.strip_prefix("$").filter(|w| !w.is_empty()).unwrap_or(word);
        if SHELL_CMDS.contains(&cmd) || starts("$ ") || starts("./") || starts("sudo ") {
            add(L::Bash, 2);
        }
        if has(" && ") || has(" | ") || has(" || ") || has("2>&1") || has(" > /dev/null") || has("2>/dev/null") || starts("if [") || l == "fi" || l == "done" || l == "then" || starts("for ") && has(" in ") && (ends("; do") || ends("do")) || has("${") || has("$(") || starts("export ") {
            add(L::Bash, 1);
        }
        if word.len() > 2 && word.starts_with("--") || l.split_whitespace().any(|w| w.starts_with("--") && w.len() > 3) {
            add(L::Bash, 1);
        }

        // PowerShell
        if PS_VERBS.iter().any(|v| has(v)) || has("$env:") || has("-ErrorAction") || has("$_.") || has("| Out-Null") || starts("param(") || has("[System.") || has("@'") || has("$PSScriptRoot") {
            add(L::Ps, 3);
        }

        // YAML
        let yaml_key = l.split_once(':').is_some_and(|(k, v)| !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '"' || c == '\'') && (v.is_empty() || v.starts_with(' ')));
        if (yaml_key || starts("- ")) && !ends(";") && !ends("{") && !ends(",") {
            yaml_lines += 1;
        }

        // CSS
        if ends("{") && (starts(".") || starts("#") && !starts("#include") || starts("@media") || starts(":root") || starts("body") || starts("html")) {
            add(L::Css, 3);
        }
        if l.split_once(':').is_some_and(|(k, _)| k.chars().all(|c| c.is_ascii_lowercase() || c == '-') && !k.is_empty()) && ends(";") {
            add(L::Css, 1);
        }

        // Lua
        if starts("local ") && has(" = ") || starts("local function") || l == "end" && !has(";") || has(" then") && starts("if ") || has("require(\"") && !ends(";") {
            add(L::Lua, 1);
        }
    }

    if yaml_lines >= 2 && yaml_lines * 3 >= code_lines * 2 {
        add(L::Yaml, yaml_lines as i32 * 2);
    }
    // Real code wins over loose shell signals like "&&" and "--flag".
    let names = ["rust", "python", "cpp", "cs", "js", "go", "sql", "bash", "powershell", "yaml", "css", "lua"];
    let (best, &top) = score.iter().enumerate().max_by_key(|&(_, s)| *s)?;
    let min = if code_lines <= 2 { 2 } else { 3 };
    (top >= min).then(|| names[best])
}

#[cfg(test)]
mod tests {
    use super::detect_lang;

    #[test]
    fn guesses() {
        let cases = [
            ("git status", Some("bash")),
            ("cargo build --release\nrm -f target/x.exe", Some("bash")),
            ("Get-ChildItem -Recurse | Where-Object { $_.Length -gt 1MB }", Some("powershell")),
            ("fn main() {\n    let mut x = vec![1];\n    println!(\"{x:?}\");\n}", Some("rust")),
            ("def foo(x):\n    return x + 1\n", Some("python")),
            ("import os\nprint(os.getcwd())", Some("python")),
            ("const x = require('fs');\nconsole.log(x);", Some("js")),
            ("{\n  \"a\": 1\n}", Some("json")),
            ("#include <vector>\nint main() { return 0; }", Some("cpp")),
            ("SELECT * FROM users WHERE id = 1;", Some("sql")),
            ("name: ci\non:\n  push:\n    branches: [main]", Some("yaml")),
            ("package main\n\nfunc main() {\n\tx := 1\n}", Some("go")),
            ("Error: something failed\nat line 3", None),
            ("Hello there, this is just prose.", None),
            ("src/app.rs\nsrc/view.rs", None),
        ];
        for (text, want) in cases {
            assert_eq!(detect_lang(text), want, "{text}");
        }
    }
}

#[cfg(test)]
mod syntax_tests {
    use super::{LineHighlighter, lang_for_path};

    #[test]
    fn languages_resolve() {
        for l in ["bash", "powershell", "ps1", "ts", "tsx", "js", "json", "rust", "rs", "python", "yaml", "yml", "cpp", "h", "cs", "go", "sql", "html", "xml", "css", "lua", "diff", "bat", "hlsl", "java", "makefile"] {
            assert!(LineHighlighter::new(l).is_some(), "{l}");
        }
        assert_eq!(lang_for_path(r"C:\x\src\view.rs").as_deref(), Some("rs"));
        assert_eq!(lang_for_path("notes.txt"), None);
    }
}

#[cfg(test)]
mod output_tests {
    use super::detect_output_lang;

    #[test]
    fn output_guesses() {
        let cargo = "   Compiling claude-grid v0.1.0 (C:\\x)\n    Finished `release` profile [optimized] target(s) in 15.24s";
        assert_eq!(detect_output_lang(cargo), None);
        assert_eq!(detect_output_lang("On branch master\nChanges not staged for commit:\n  modified: src/view.rs"), None);
        assert_eq!(detect_output_lang("{\"a\": 1, \"b\": [1, 2]}"), Some("json"));
        assert_eq!(detect_output_lang("diff --git a/x b/x\n@@ -1 +1 @@\n-a\n+b"), Some("diff"));
        assert_eq!(detect_output_lang("fn main() {\n    let mut v = vec![1];\n    println!(\"{v:?}\");\n}"), Some("rust"));
        assert_eq!(detect_output_lang("Tests passed. All good.\nNothing to do here."), None);
    }
}
