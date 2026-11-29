use regex::Regex;
use std::time::Duration;

/// Grup robots.txt: (daftar user-agent, baris aturan key/value)
type Group = (Vec<String>, Vec<(String, String)>);

/// Aturan robots.txt yang berlaku untuk user-agent kita (RFC 9309)
#[derive(Debug, Clone, Default)]
pub struct Robots {
    /// (pola, allow?, panjang pola asli untuk aturan longest-match)
    rules: Vec<(Regex, bool, usize)>,
    pub crawl_delay: Option<Duration>,
    pub sitemaps: Vec<String>,
}

impl Robots {
    /// Robots kosong: semua URL diizinkan (dipakai bila robots.txt tidak ada / gagal diambil)
    pub fn allow_all() -> Self {
        Self::default()
    }

    /// Parse robots.txt. Grup yang cocok dengan `agent_token` diprioritaskan; fallback ke `*`.
    pub fn parse(content: &str, agent_token: &str) -> Self {
        let token = agent_token.to_ascii_lowercase();
        let mut sitemaps = Vec::new();

        // Kumpulkan grup: (daftar user-agent, baris aturan)
        let mut groups: Vec<Group> = Vec::new();
        let mut in_agent_block = false;
        for line in content.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once(':') else { continue };
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim().to_string());
            match key.as_str() {
                "sitemap" => sitemaps.push(value),
                "user-agent" => {
                    if !in_agent_block {
                        groups.push((Vec::new(), Vec::new()));
                    }
                    if let Some(g) = groups.last_mut() {
                        g.0.push(value.to_ascii_lowercase());
                    }
                    in_agent_block = true;
                }
                _ => {
                    in_agent_block = false;
                    if let Some(g) = groups.last_mut() {
                        g.1.push((key, value));
                    }
                }
            }
        }

        let specific: Vec<_> = groups
            .iter()
            .filter(|(agents, _)| agents.iter().any(|a| a != "*" && token.contains(a.as_str())))
            .collect();
        let chosen = if specific.is_empty() {
            groups.iter().filter(|(agents, _)| agents.iter().any(|a| a == "*")).collect()
        } else {
            specific
        };

        let mut robots = Robots { sitemaps, ..Default::default() };
        for (_, lines) in chosen {
            for (key, value) in lines {
                match key.as_str() {
                    "allow" | "disallow" if !value.is_empty() => {
                        if let Some(re) = pattern_to_regex(value) {
                            robots.rules.push((re, key == "allow", value.len()));
                        }
                    }
                    "crawl-delay" => {
                        robots.crawl_delay = value.parse::<f64>().ok().filter(|d| *d >= 0.0).map(Duration::from_secs_f64)
                    }
                    _ => {}
                }
            }
        }
        robots
    }

    /// Cek path (+query) terhadap aturan. Longest match menang; seri -> allow.
    pub fn is_allowed(&self, path_and_query: &str) -> bool {
        self.rules
            .iter()
            .filter(|(re, _, _)| re.is_match(path_and_query))
            .max_by_key(|(_, allow, len)| (*len, *allow))
            .is_none_or(|(_, allow, _)| *allow)
    }
}

/// `*` = wildcard, `$` di akhir = anchor akhir path; sisanya literal prefix
fn pattern_to_regex(pattern: &str) -> Option<Regex> {
    let (body, anchored) = match pattern.strip_suffix('$') {
        Some(b) => (b, true),
        None => (pattern, false),
    };
    let escaped = body.split('*').map(regex::escape).collect::<Vec<_>>().join(".*");
    Regex::new(&format!("^{escaped}{}", if anchored { "$" } else { "" })).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TXT: &str = "
User-agent: *
Disallow: /private
Allow: /private/public
Disallow: /*.pdf$
Crawl-delay: 2

User-agent: EAY-Scraper
User-agent: other
Disallow: /only-for-us

Sitemap: https://ex.com/sitemap.xml # comment
";

    #[test]
    fn specific_group_wins_over_wildcard() {
        let r = Robots::parse(TXT, "eay-scraper");
        assert!(!r.is_allowed("/only-for-us/x"));
        assert!(r.is_allowed("/private")); // aturan grup * tidak berlaku
        assert_eq!(r.crawl_delay, None);
        assert_eq!(r.sitemaps, ["https://ex.com/sitemap.xml"]);
    }

    #[test]
    fn wildcard_group_longest_match_and_patterns() {
        let r = Robots::parse(TXT, "somebot");
        assert!(!r.is_allowed("/private/x"));
        assert!(r.is_allowed("/private/public/x"));
        assert!(!r.is_allowed("/docs/a.pdf"));
        assert!(r.is_allowed("/docs/a.pdf?download=1"));
        assert!(r.is_allowed("/news/1"));
        assert_eq!(r.crawl_delay, Some(Duration::from_secs(2)));
    }

    #[test]
    fn empty_disallow_allows_everything() {
        let r = Robots::parse("User-agent: *\nDisallow:\n", "x");
        assert!(r.is_allowed("/anything"));
    }
}
