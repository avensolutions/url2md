mod config;

use clap::{CommandFactory, Parser};
use reqwest::blocking::{Client, multipart};
use scraper::{Html, Selector};
use serde::Deserialize;
use slug::slugify;
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::process;
use url::Url;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Parser)]
#[command(
    name = "tomd",
    version,
    about = "Convert URLs to Markdown via Cloudflare Workers AI"
)]
struct Cli {
    /// URL to fetch and convert
    url: String,

    /// Output directory (defaults to current directory)
    #[arg(short, long, default_value = ".")]
    output: PathBuf,

    /// Recursively convert linked pages (depth: 1 = immediate links, 2 = two levels deep, etc.)
    #[arg(short, long, default_value_t = 0)]
    recursive: u32,

    /// Cloudflare account ID (or set CLOUDFLARE_ACCOUNT_ID)
    #[arg(long, env = "CLOUDFLARE_ACCOUNT_ID")]
    account_id: Option<String>,

    /// Cloudflare API token (or set CLOUDFLARE_API_TOKEN)
    #[arg(long, env = "CLOUDFLARE_API_TOKEN")]
    api_token: Option<String>,
}

// ---------------------------------------------------------------------------
// Cloudflare API types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ApiResponse {
    success: bool,
    #[serde(default)]
    errors: Vec<ApiError>,
    result: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ApiError {
    message: String,
}

#[derive(Deserialize)]
struct ConversionResult {
    format: String,
    data: Option<String>,
    error: Option<String>,
    #[serde(default)]
    tokens: u64,
}

// ---------------------------------------------------------------------------
// Page fetching
// ---------------------------------------------------------------------------

struct FetchedPage {
    bytes: Vec<u8>,
    content_type: String,
}

fn fetch_url(client: &Client, url: &str) -> Result<FetchedPage, String> {
    let resp = client
        .get(url)
        .send()
        .map_err(|e| format!("fetch failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .to_string();

    let bytes = resp
        .bytes()
        .map_err(|e| format!("read body: {e}"))?
        .to_vec();
    Ok(FetchedPage {
        bytes,
        content_type,
    })
}

// ---------------------------------------------------------------------------
// Title extraction and filename generation
// ---------------------------------------------------------------------------

fn extract_title(html: &str) -> Option<String> {
    let doc = Html::parse_document(html);
    let sel = Selector::parse("title").ok()?;
    doc.select(&sel)
        .next()
        .map(|el| el.text().collect::<String>().trim().to_string())
        .filter(|t| !t.is_empty())
}

fn title_to_filename(title: &str) -> String {
    // strip common suffixes like " | Site Name" or " - Site Name"
    let cleaned = title.split(&['|', '-'][..]).next().unwrap_or(title).trim();

    let s = slugify(cleaned);
    if s.is_empty() {
        return "untitled".to_string();
    }
    s
}

fn filename_from_url_fallback(url: &Url) -> String {
    let path = url.path().trim_end_matches('/');
    if let Some(seg) = path.rsplit('/').next() {
        if !seg.is_empty() {
            let stem = seg
                .strip_suffix(".html")
                .or(seg.strip_suffix(".htm"))
                .unwrap_or(seg);
            let s = slugify(stem);
            if !s.is_empty() {
                return s;
            }
        }
    }
    slugify(url.host_str().unwrap_or("page"))
}

fn make_unique(base: &str, ext: &str, existing: &HashSet<String>) -> String {
    let candidate = format!("{base}{ext}");
    if !existing.contains(&candidate) {
        return candidate;
    }
    for i in 2..1000 {
        let candidate = format!("{base}-{i}{ext}");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    format!("{base}-{}{ext}", rand_suffix())
}

fn rand_suffix() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos()
}

// ---------------------------------------------------------------------------
// Link extraction with heuristics
// ---------------------------------------------------------------------------

/// Elements whose descendant links should be ignored
const SKIP_ANCESTORS: &[&str] = &["nav", "header", "footer", "aside"];

/// Class/id substrings that signal non-content regions
const SKIP_ATTR_PATTERNS: &[&str] = &[
    "nav",
    "menu",
    "sidebar",
    "footer",
    "header",
    "breadcrumb",
    "pagination",
    "social",
    "share",
    "cookie",
    "banner",
    "toolbar",
    "topbar",
    "bottombar",
    "skip-link",
];

/// URL path segments that signal non-content pages
const SKIP_PATH_PATTERNS: &[&str] = &[
    "/login",
    "/logout",
    "/signup",
    "/register",
    "/signin",
    "/auth",
    "/oauth",
    "/sso",
    "/terms",
    "/privacy",
    "/cookie",
    "/legal",
    "/disclaimer",
    "/contact",
    "/about",
    "/careers",
    "/jobs",
    "/search",
    "/cart",
    "/checkout",
    "/account",
    "/settings",
    "/feed",
    "/rss",
    "/atom",
    "/sitemap",
    "/cdn-cgi/",
    "/wp-admin",
    "/wp-login",
];

/// File extensions that aren't useful to convert
const SKIP_EXTENSIONS: &[&str] = &[
    ".zip", ".tar", ".gz", ".pdf", ".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".mp4",
    ".mp3", ".wav", ".css", ".js", ".json", ".xml", ".woff", ".woff2", ".ttf",
];

fn extract_content_links(html: &str, base_url: &Url) -> Vec<Url> {
    let doc = Html::parse_document(html);
    let a_sel = Selector::parse("a[href]").unwrap();
    let skip_ancestor_sels: Vec<Selector> = SKIP_ANCESTORS
        .iter()
        .filter_map(|s| Selector::parse(s).ok())
        .collect();

    let mut links = Vec::new();
    let mut seen = HashSet::new();

    'outer: for el in doc.select(&a_sel) {
        let href = match el.value().attr("href") {
            Some(h) => h,
            None => continue,
        };

        // skip anchors, javascript, mailto
        if href.starts_with('#')
            || href.starts_with("javascript:")
            || href.starts_with("mailto:")
            || href.starts_with("tel:")
        {
            continue;
        }

        // check if this <a> is inside a skip-ancestor element
        for ancestor_sel in &skip_ancestor_sels {
            // walk up through parent elements
            if is_inside_skip_ancestor(&el, &doc, ancestor_sel) {
                continue 'outer;
            }
        }

        // check class/id on the <a> itself and its parents for skip patterns
        if has_skip_attributes(&el) {
            continue;
        }

        // resolve relative URLs
        let resolved = match base_url.join(href) {
            Ok(u) => u,
            Err(_) => continue,
        };

        // same origin only
        if resolved.host_str() != base_url.host_str() {
            continue;
        }

        // skip non-content paths
        let path_lower = resolved.path().to_lowercase();
        if SKIP_PATH_PATTERNS.iter().any(|p| path_lower.contains(p)) {
            continue;
        }

        // skip file downloads
        if SKIP_EXTENSIONS.iter().any(|ext| path_lower.ends_with(ext)) {
            continue;
        }

        // normalize: strip fragment, keep path+query
        let mut normalized = resolved.clone();
        normalized.set_fragment(None);

        let key = normalized.as_str().to_string();
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        links.push(normalized);
    }

    links
}

fn is_inside_skip_ancestor(
    el: &scraper::ElementRef,
    _doc: &Html,
    _ancestor_sel: &Selector,
) -> bool {
    // walk up parent chain checking tag names
    for ancestor in el.ancestors() {
        if let Some(ancestor_el) = ancestor.value().as_element() {
            let tag = ancestor_el.name().to_lowercase();
            if SKIP_ANCESTORS.contains(&tag.as_str()) {
                return true;
            }
            // also check class/id on ancestors
            if element_has_skip_class_or_id(ancestor_el) {
                return true;
            }
        }
    }
    false
}

fn has_skip_attributes(el: &scraper::ElementRef) -> bool {
    element_has_skip_class_or_id(el.value())
}

fn element_has_skip_class_or_id(el: &scraper::node::Element) -> bool {
    let class_attr = el.attr("class").unwrap_or("");
    let id_attr = el.attr("id").unwrap_or("");
    let role_attr = el.attr("role").unwrap_or("");

    let combined = format!("{class_attr} {id_attr} {role_attr}").to_lowercase();

    SKIP_ATTR_PATTERNS.iter().any(|pat| combined.contains(pat))
}

// ---------------------------------------------------------------------------
// Cloudflare toMarkdown API
// ---------------------------------------------------------------------------

fn convert_to_markdown(
    client: &Client,
    content: &[u8],
    filename: &str,
    content_type: &str,
    account_id: &str,
    api_token: &str,
) -> Result<ConversionResult, String> {
    let part = multipart::Part::bytes(content.to_vec())
        .file_name(filename.to_string())
        .mime_str(content_type)
        .map_err(|e| format!("mime error: {e}"))?;

    let form = multipart::Form::new().part("files", part);

    let api_url = format!(
        "https://api.cloudflare.com/client/v4/accounts/{}/ai/tomarkdown",
        account_id
    );

    let resp = client
        .post(&api_url)
        .header("Authorization", format!("Bearer {api_token}"))
        .multipart(form)
        .send()
        .map_err(|e| format!("API request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().unwrap_or_default();
        return Err(format!("API HTTP {status}: {body}"));
    }

    let api_data: ApiResponse = resp.json().map_err(|e| format!("parse response: {e}"))?;

    if !api_data.success {
        let msgs: Vec<String> = api_data.errors.iter().map(|e| e.message.clone()).collect();
        return Err(format!("API error: {}", msgs.join(", ")));
    }

    let result_value = api_data.result.ok_or("no result from API")?;

    let results: Vec<ConversionResult> = if result_value.is_array() {
        serde_json::from_value(result_value).map_err(|e| format!("parse results: {e}"))?
    } else {
        let single: ConversionResult =
            serde_json::from_value(result_value).map_err(|e| format!("parse result: {e}"))?;
        vec![single]
    };

    results
        .into_iter()
        .next()
        .ok_or_else(|| "empty results array".to_string())
}

// ---------------------------------------------------------------------------
// Crawl orchestration
// ---------------------------------------------------------------------------

struct CrawlJob {
    url: Url,
    depth: u32,
}

fn run(cli: &Cli, account_id: &str, api_token: &str) {
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .unwrap();

    // ensure output dir exists
    if !cli.output.exists() {
        fs::create_dir_all(&cli.output).unwrap_or_else(|e| {
            eprintln!("Error creating output dir {:?}: {e}", cli.output);
            process::exit(1);
        });
    }

    let seed_url = Url::parse(&cli.url).unwrap_or_else(|e| {
        eprintln!("Invalid URL: {e}");
        process::exit(1);
    });

    let mut queue: VecDeque<CrawlJob> = VecDeque::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut used_filenames: HashSet<String> = HashSet::new();
    let mut converted = 0u32;
    let mut failed = 0u32;

    queue.push_back(CrawlJob {
        url: seed_url,
        depth: 0,
    });

    while let Some(job) = queue.pop_front() {
        let url_str = job.url.as_str().to_string();
        if visited.contains(&url_str) {
            continue;
        }
        visited.insert(url_str.clone());

        let depth_marker = if job.depth > 0 {
            format!("[depth {}] ", job.depth)
        } else {
            String::new()
        };

        eprintln!("{depth_marker}Fetching {url_str} ...");

        let page = match fetch_url(&client, &url_str) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("  SKIP: {e}");
                failed += 1;
                continue;
            }
        };

        let is_html = page.content_type.contains("html");

        // extract title and links from HTML content
        let html_str = if is_html {
            String::from_utf8_lossy(&page.bytes).to_string()
        } else {
            String::new()
        };

        // generate filename from page title
        let base_name = if is_html {
            match extract_title(&html_str) {
                Some(title) => {
                    eprintln!("  title: {title}");
                    title_to_filename(&title)
                }
                None => filename_from_url_fallback(&job.url),
            }
        } else {
            filename_from_url_fallback(&job.url)
        };

        let out_filename = make_unique(&base_name, ".md", &used_filenames);
        used_filenames.insert(out_filename.clone());

        // convert via API
        let send_name = job
            .url
            .path_segments()
            .and_then(|mut s| s.next_back())
            .filter(|s| !s.is_empty())
            .unwrap_or("page.html")
            .to_string();

        eprintln!("  converting ({} bytes) ...", page.bytes.len());

        match convert_to_markdown(
            &client,
            &page.bytes,
            &send_name,
            &page.content_type,
            account_id,
            api_token,
        ) {
            Ok(result) => {
                if result.format == "error" {
                    eprintln!(
                        "  CONVERSION ERROR: {}",
                        result.error.as_deref().unwrap_or("unknown")
                    );
                    failed += 1;
                } else {
                    let md = config::clean_markdown(&result.data.unwrap_or_default());
                    let out_path: PathBuf = cli.output.join(&out_filename);                    
                    if let Err(e) = fs::write(&out_path, &md) {
                        eprintln!("  ERROR writing {:?}: {e}", out_path);
                        failed += 1;
                    } else {
                        eprintln!(
                            "  -> {:?} ({} tokens, {} bytes)",
                            out_path,
                            result.tokens,
                            md.len()
                        );
                        converted += 1;
                    }
                }
            }
            Err(e) => {
                eprintln!("  API ERROR: {e}");
                failed += 1;
            }
        }

        // extract links for recursive crawling
        if is_html && job.depth < cli.recursive {
            let links = extract_content_links(&html_str, &job.url);
            let new_count = links
                .iter()
                .filter(|l| !visited.contains(l.as_str()))
                .count();
            if new_count > 0 {
                eprintln!("  found {} content links to crawl", new_count);
            }
            for link in links {
                if !visited.contains(link.as_str()) {
                    queue.push_back(CrawlJob {
                        url: link,
                        depth: job.depth + 1,
                    });
                }
            }
        }
    }

    eprintln!("---");
    eprintln!(
        "done: {converted} converted, {failed} failed, {} visited",
        visited.len()
    );
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn main() {
    let cli = Cli::parse();

    let account_id = match &cli.account_id {
        Some(id) => id.clone(),
        None => {
            eprintln!("\x1b[31mError:\x1b[0m account ID required (--account-id or CLOUDFLARE_ACCOUNT_ID)\n");
            let _ = Cli::command().print_help();
            process::exit(1);
        }
    };

    let api_token = match &cli.api_token {
        Some(t) => t.clone(),
        None => {
            eprintln!("\x1b[31mError:\x1b[0m API token required (--api-token or CLOUDFLARE_API_TOKEN)\n");
            let _ = Cli::command().print_help();
            process::exit(1);
        }
    };

    run(&cli, &account_id, &api_token);
}