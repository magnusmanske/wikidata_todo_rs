//! Regexes for static patterns. A pattern that fails to compile is `None`
//! instead of a panic; each module's tests check that its patterns compile.

use regex::Regex;

/// Compiles `pattern`, or `None` if it is invalid.
pub fn compile(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}
