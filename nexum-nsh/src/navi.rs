//! `navi-router` integration (feature = `navi`).
//!
//! Turns an NSH link into a [`Location`], rebasing the host of a
//! custom-scheme link into the first path segment: navi's
//! [`Location::from_url`] drops the host, so `myapp://orders/42` would
//! otherwise become `/42`.

use navi_router_core::Location;
use nsh_core::url_scheme::AppLinks;

/// Parses `url` into a navi [`Location`] when NSH claims it
/// ([`AppLinks::check`]), rebasing a custom scheme's host into the path.
///
/// `myapp://orders/42` becomes `/orders/42`; an `https` web link keeps only
/// its path (`https://example.com/orders/42` becomes `/orders/42`). Query
/// and fragment are preserved.
#[must_use]
pub fn location_from(links: &AppLinks, url: &str) -> Option<Location> {
    if links.check(url).is_err() {
        return None;
    }
    Some(Location::new(&rebase(url)?))
}

/// The navi path of `url`: its path prefixed by the host for a custom
/// scheme (`myapp://orders/42` → `/orders/42`), the path alone for `https`
/// (whose host is the web link's domain).
fn rebase(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let mut path = String::new();
    if parsed.scheme() != "https"
        && let Some(host) = parsed.host_str()
        && !host.is_empty()
    {
        path.push('/');
        path.push_str(host);
    }
    path.push_str(parsed.path());
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    if let Some(query) = parsed.query() {
        path.push('?');
        path.push_str(query);
    }
    if let Some(fragment) = parsed.fragment() {
        path.push('#');
        path.push_str(fragment);
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use nsh_core::url_scheme::{AppLinks, WebLink};

    use super::{location_from, rebase};

    fn links() -> AppLinks {
        AppLinks::new(
            vec!["myapp".to_owned()],
            vec![WebLink::new("example.com", ["/orders/*"]).expect("valid web link")],
        )
    }

    #[test]
    fn custom_scheme_host_is_rebased_as_the_first_segment() {
        let location = location_from(&links(), "myapp://orders/42").expect("claimed link");
        assert_eq!(location.pathname, "/orders/42");
    }

    #[test]
    fn continuation_form_needs_no_rebasing() {
        let location = location_from(&links(), "myapp:///orders/42").expect("claimed link");
        assert_eq!(location.pathname, "/orders/42");
    }

    #[test]
    fn query_and_fragment_are_preserved() {
        let location =
            location_from(&links(), "myapp://orders/42?tab=lines#top").expect("claimed link");
        assert_eq!(location.pathname, "/orders/42");
        assert_eq!(location.search.to_string(), "{\"tab\":\"lines\"}");
        assert_eq!(location.hash, "top");
    }

    #[test]
    fn https_web_link_keeps_its_path_without_the_host() {
        let location =
            location_from(&links(), "https://example.com/orders/42").expect("claimed web link");
        assert_eq!(location.pathname, "/orders/42");
    }

    #[test]
    fn unclaimed_links_are_rejected() {
        assert!(location_from(&links(), "otherapp://orders/42").is_none());
        assert!(location_from(&links(), "https://example.org/orders/42").is_none());
        assert!(location_from(&links(), "https://example.com/elsewhere").is_none());
        assert!(location_from(&links(), "not a url").is_none());
    }

    #[test]
    fn rebase_handles_a_scheme_only_link() {
        assert_eq!(rebase("myapp:").as_deref(), Some("/"));
    }
}
