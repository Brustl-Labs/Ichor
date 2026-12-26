use ichor_manifest::active_toolchain_version;
use ichor_span::suggest_near_names;

/// A single Markdown section parsed from an embedded guide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuideSection {
    pub heading: String,
    pub level: usize,
    pub content: String,
}

/// An offline language or CLI guide embedded in the `ichor` binary.
#[derive(Debug, Clone, Copy)]
pub struct GuideTopic {
    pub slug: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
    pub aliases: &'static [&'static str],
    pub markdown: &'static str,
}

/// All embedded offline guides bundled directly in the binary.
pub const EMBEDDED_GUIDES: &[GuideTopic] = &[
    GuideTopic {
        slug: "quickstart",
        title: "Ichor Quickstart",
        summary: "Create, test, and run a new .ichor project in under 30 seconds",
        aliases: &["start", "getting-started", "new", "hello"],
        markdown: include_str!("../guides/quickstart.md"),
    },
    GuideTopic {
        slug: "syntax",
        title: "Ichor Syntax Reference",
        summary: "Functions, structs, attributes, variables, control flow, imports, and doc comments",
        aliases: &["lang", "language", "grammar"],
        markdown: include_str!("../guides/syntax.md"),
    },
    GuideTopic {
        slug: "types",
        title: "Ichor Type System",
        summary: "Primitives, structs, arrays, Box<T>, Simd<T, N>, references, pointers, and casts",
        aliases: &["type", "primitives", "simd"],
        markdown: include_str!("../guides/types.md"),
    },
    GuideTopic {
        slug: "ownership",
        title: "Ownership and Borrowing",
        summary: "Move semantics, &T/&mut T aliasing rules, NLL, deterministic RAII Drop, and borrowck tips",
        aliases: &["borrow", "borrowck", "borrowing", "memory", "raii"],
        markdown: include_str!("../guides/ownership.md"),
    },
    GuideTopic {
        slug: "concurrency",
        title: "Concurrency and Structured Tasks",
        summary: "Send/Sync auto-traits, async/await, structured scope blocks, and std::sync/std::tasks",
        aliases: &["async", "tasks", "sync", "scope", "threads"],
        markdown: include_str!("../guides/concurrency.md"),
    },
    GuideTopic {
        slug: "unsafe",
        title: "Unsafe Blocks and FFI Boundaries",
        summary: "Explicit unsafe operations (E0401-E0405), extern FFI, and package capability gates",
        aliases: &["ffi", "extern", "raw-pointers", "safety"],
        markdown: include_str!("../guides/unsafe.md"),
    },
    GuideTopic {
        slug: "packages",
        title: "Packages, Workspaces, and Capabilities",
        summary: "ichor.toml manifests, workspaces, ichor.lock, default-deny host capabilities, and toolchains",
        aliases: &["pkg", "manifest", "workspace", "capabilities", "toml"],
        markdown: include_str!("../guides/packages.md"),
    },
    GuideTopic {
        slug: "cli",
        title: "Ichor CLI Reference",
        summary: "All ichor subcommands, backends (--dev/--release), emit modes, and discovery flags",
        aliases: &["commands", "flags", "options", "backends"],
        markdown: include_str!("../guides/cli.md"),
    },
    GuideTopic {
        slug: "stdlib",
        title: "Ichor Standard Library and Built-ins",
        summary: "Standard library modules (std::*) and built-in compiler intrinsics",
        aliases: &["std", "builtins", "collections", "io"],
        markdown: include_str!("../guides/stdlib.md"),
    },
    GuideTopic {
        slug: "diagnostics",
        title: "Diagnostics and Error Codes",
        summary: "Error code ranges (E01xx-E05xx) and tty/compact/json/sarif output formats",
        aliases: &["errors", "error-codes", "sarif", "json"],
        markdown: include_str!("../guides/diagnostics.md"),
    },
];

/// Returns all embedded guide topics.
pub fn list_guides() -> &'static [GuideTopic] {
    EMBEDDED_GUIDES
}

/// Looks up an embedded guide by canonical slug or alias (case-insensitive).
pub fn find_guide(query: &str) -> Option<&'static GuideTopic> {
    let norm = query.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return None;
    }
    EMBEDDED_GUIDES
        .iter()
        .find(|g| g.slug == norm || g.aliases.iter().any(|a| *a == norm))
}

/// Formats a helpful error message when a guide topic is not found.
pub fn unknown_guide_error(query: &str) -> String {
    let slugs: Vec<&str> = EMBEDDED_GUIDES.iter().map(|g| g.slug).collect();
    let mut candidates: Vec<&str> = slugs.clone();
    for g in EMBEDDED_GUIDES {
        for a in g.aliases {
            candidates.push(*a);
        }
    }
    let suggestions = suggest_near_names(query, candidates, 3);
    let mut msg = format!("unknown guide topic `{}`", query);
    if !suggestions.is_empty() {
        msg.push_str(&format!("\n  did you mean: {}", suggestions.join(", ")));
    }
    msg.push_str(&format!(
        "\n  available topics: {}\n  hint: run `ichor guide list` to see all offline topics",
        slugs.join(", ")
    ));
    msg
}

/// Parses a Markdown document into structured heading sections.
pub fn parse_guide_sections(markdown: &str) -> Vec<GuideSection> {
    let mut sections: Vec<GuideSection> = Vec::new();
    let mut current_heading: Option<(String, usize)> = None;
    let mut current_lines: Vec<&str> = Vec::new();
    let mut in_fence = false;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            current_lines.push(line);
            continue;
        }
        if !in_fence && trimmed.starts_with('#') {
            let level = trimmed.chars().take_while(|c| *c == '#').count();
            let rest = trimmed[level..].trim();
            if level >= 1 && level <= 6 && !rest.is_empty() {
                if let Some((heading, prev_level)) = current_heading.take() {
                    sections.push(GuideSection {
                        heading,
                        level: prev_level,
                        content: current_lines.join("\n").trim().to_string(),
                    });
                    current_lines.clear();
                }
                current_heading = Some((rest.to_string(), level));
                continue;
            }
        }
        current_lines.push(line);
    }

    if let Some((heading, level)) = current_heading {
        sections.push(GuideSection {
            heading,
            level,
            content: current_lines.join("\n").trim().to_string(),
        });
    }

    sections
}

/// Minimal, allocation-light JSON string escaper (zero external dependencies).
pub(crate) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Renders the topic index as human-readable terminal text.
pub fn render_guide_list_text() -> String {
    let ver = active_toolchain_version();
    let mut out = format!("Ichor Offline Guides (v{ver})\n\n");
    for g in EMBEDDED_GUIDES {
        out.push_str(&format!("  {:<14} {}\n", g.slug, g.summary));
    }
    out.push_str("\nUsage:\n  ichor guide <topic>\n  ichor guide <topic> --json\n");
    out
}

/// Renders the topic index as structured JSON.
pub fn render_guide_list_json() -> String {
    let ver = active_toolchain_version();
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"version\": {},\n", json_escape(&ver)));
    out.push_str("  \"topics\": [\n");
    for (i, g) in EMBEDDED_GUIDES.iter().enumerate() {
        let sections = parse_guide_sections(g.markdown);
        out.push_str("    {\n");
        out.push_str(&format!("      \"slug\": {},\n", json_escape(g.slug)));
        out.push_str(&format!("      \"title\": {},\n", json_escape(g.title)));
        out.push_str(&format!("      \"summary\": {},\n", json_escape(g.summary)));
        let aliases_json: Vec<String> = g.aliases.iter().map(|a| json_escape(a)).collect();
        out.push_str(&format!("      \"aliases\": [{}],\n", aliases_json.join(", ")));
        let headings_json: Vec<String> = sections
            .iter()
            .map(|s| json_escape(&s.heading))
            .collect();
        out.push_str(&format!("      \"sections\": [{}]\n", headings_json.join(", ")));
        if i + 1 < EMBEDDED_GUIDES.len() {
            out.push_str("    },\n");
        } else {
            out.push_str("    }\n");
        }
    }
    out.push_str("  ]\n}\n");
    out
}

/// Renders a single guide as human-readable terminal text.
pub fn render_guide_text(guide: &GuideTopic) -> String {
    let ver = active_toolchain_version();
    format!(
        "<!-- ichor v{ver} | guide: {} -->\n{}",
        guide.slug, guide.markdown
    )
}

/// Renders a single guide as structured JSON with metadata, parsed sections, and raw Markdown.
pub fn render_guide_json(guide: &GuideTopic) -> String {
    let ver = active_toolchain_version();
    let sections = parse_guide_sections(guide.markdown);
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"version\": {},\n", json_escape(&ver)));
    out.push_str(&format!("  \"slug\": {},\n", json_escape(guide.slug)));
    out.push_str(&format!("  \"title\": {},\n", json_escape(guide.title)));
    out.push_str(&format!("  \"summary\": {},\n", json_escape(guide.summary)));
    let aliases_json: Vec<String> = guide.aliases.iter().map(|a| json_escape(a)).collect();
    out.push_str(&format!("  \"aliases\": [{}],\n", aliases_json.join(", ")));
    out.push_str("  \"sections\": [\n");
    for (i, sec) in sections.iter().enumerate() {
        out.push_str("    {\n");
        out.push_str(&format!("      \"heading\": {},\n", json_escape(&sec.heading)));
        out.push_str(&format!("      \"level\": {},\n", sec.level));
        out.push_str(&format!("      \"content\": {}\n", json_escape(&sec.content)));
        if i + 1 < sections.len() {
            out.push_str("    },\n");
        } else {
            out.push_str("    }\n");
        }
    }
    out.push_str("  ],\n");
    out.push_str(&format!("  \"markdown\": {}\n", json_escape(guide.markdown)));
    out.push_str("}\n");
    out
}
