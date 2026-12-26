//! Versions and version ranges in plugin.toml.
//!
//! Ranges are written the way Forge and NeoForge (and Maven) write them:
//!   "[1.0,2.0)"          1.0 up to but not including 2.0
//!   "[1.0,)"             1.0 or later
//!   "(,2.0]"             up to and including 2.0
//!   "[1.2]"              exactly 1.2
//!   "[1.0,1.2),[1.3,)"   either range
//! Nothing else: no wildcard, no bare version.
//!
//! A version is dot-separated numbers ("0.1.0"); missing parts count as 0, so "1.2"
//! equals "1.2.0". A suffix after "-" marks a pre-release, which comes before the
//! release itself: "0.2.0-beta" < "0.2.0".

use std::cmp::Ordering;

#[derive(Clone, Debug)]
pub struct Version {
    parts: Vec<u64>,
    pre: Option<String>,
    text: String,
}

impl Version {
    pub fn parse(s: &str) -> Result<Version, String> {
        let s = s.trim();
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (s, None),
        };
        if core.is_empty() {
            return Err(format!("\"{s}\" is not a version"));
        }
        let parts = core
            .split('.')
            .map(|p| p.parse::<u64>().map_err(|_| format!("\"{s}\" is not a version (expected numbers like 1.2.0)")))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Version { parts, pre, text: s.to_string() })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl PartialEq for Version {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for Version {}
impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Version {
    fn cmp(&self, o: &Self) -> Ordering {
        let n = self.parts.len().max(o.parts.len());
        for i in 0..n {
            let (a, b) = (self.parts.get(i).copied().unwrap_or(0), o.parts.get(i).copied().unwrap_or(0));
            if a != b {
                return a.cmp(&b);
            }
        }
        match (&self.pre, &o.pre) {
            (None, None) => Ordering::Equal,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(a), Some(b)) => a.cmp(b),
        }
    }
}

#[derive(Clone, Debug)]
struct Bound {
    v: Version,
    inclusive: bool,
}

#[derive(Clone, Debug)]
struct Interval {
    low: Option<Bound>,
    high: Option<Bound>,
}

impl Interval {
    fn contains(&self, v: &Version) -> bool {
        let lo = match &self.low {
            None => true,
            Some(b) => if b.inclusive { v >= &b.v } else { v > &b.v },
        };
        let hi = match &self.high {
            None => true,
            Some(b) => if b.inclusive { v <= &b.v } else { v < &b.v },
        };
        lo && hi
    }
}

#[derive(Clone, Debug)]
pub struct Range {
    any: Vec<Interval>,
    text: String,
}

impl std::fmt::Display for Range {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl Range {
    pub fn parse(s: &str) -> Result<Range, String> {
        let text = s.trim().to_string();
        let bad = |why: &str| Err(format!("\"{text}\" is not a version range: {why}"));
        if !text.starts_with('[') && !text.starts_with('(') {
            return bad("write it with brackets, like [1.2,) or [1.2,2.0)");
        }
        let mut any = Vec::new();
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let open = rest.chars().next().unwrap();
            if open != '[' && open != '(' {
                return bad("each range starts with [ or (");
            }
            let Some(end) = rest.find([']', ')']) else { return bad("a range is not closed with ] or )") };
            let close = rest.as_bytes()[end] as char;
            let inner = &rest[1..end];
            let interval = match inner.split_once(',') {
                None => {
                    // [1.2]: exactly that version
                    if open != '[' || close != ']' {
                        return bad("an exact version is written [1.2]");
                    }
                    let v = Version::parse(inner)?;
                    Interval { low: Some(Bound { v: v.clone(), inclusive: true }), high: Some(Bound { v, inclusive: true }) }
                }
                Some((lo, hi)) => {
                    let low = if lo.trim().is_empty() { None } else { Some(Bound { v: Version::parse(lo)?, inclusive: open == '[' }) };
                    let high = if hi.trim().is_empty() { None } else { Some(Bound { v: Version::parse(hi)?, inclusive: close == ']' }) };
                    Interval { low, high }
                }
            };
            any.push(interval);
            rest = rest[end + 1..].trim_start();
            if let Some(r) = rest.strip_prefix(',') {
                rest = r.trim_start();
                if rest.is_empty() {
                    return bad("nothing after the last comma");
                }
            } else if !rest.is_empty() {
                return bad("ranges are separated by commas");
            }
        }
        Ok(Range { any, text })
    }

    pub fn contains(&self, v: &Version) -> bool {
        self.any.iter().any(|i| i.contains(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ok(r: &str, v: &str) -> bool {
        Range::parse(r).unwrap().contains(&Version::parse(v).unwrap())
    }
    #[test]
    fn ranges() {
        assert!(ok("[0.1,0.2)", "0.1.0"));
        assert!(ok("[0.1,0.2)", "0.1.9"));
        assert!(!ok("[0.1,0.2)", "0.2.0"));
        assert!(ok("[0.1,0.2)", "0.2.0-beta")); // a pre-release of 0.2 comes before 0.2
        assert!(ok("[1.0,)", "7.3"));
        assert!(!ok("[1.0,)", "0.9"));
        assert!(ok("(,2.0]", "2.0.0"));
        assert!(!ok("(,2.0)", "2.0"));
        assert!(ok("[1.2]", "1.2.0"));
        assert!(!ok("[1.2]", "1.2.1"));
        assert!(ok("[1.0,1.2),[1.3,)", "1.4"));
        assert!(!ok("[1.0,1.2),[1.3,)", "1.2.5"));
        assert!(Range::parse("1.2").is_err());
        assert!(Range::parse("*").is_err());
        assert!(Range::parse("(,)").is_ok()); // (a range open at both ends is still written out)
        assert!(Range::parse("[1.0,2.0").is_err());
        assert!(Range::parse("[1.0,2.0) [3,)").is_err());
        assert!(Version::parse("1.x").is_err());
    }
}
