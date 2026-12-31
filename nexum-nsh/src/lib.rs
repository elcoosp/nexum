//! Native Shell (NSH) adapter for nexum deep linking.
//!
//! NSH already owns the whole deep-link chain: declaration in `nsh.json`
//! (`schemes`, `links`, `handoff`), OS registration by the runners, URL
//! filtering ([`AppLinks::check`]), the pre-listener queue (16 links) and
//! the cold-start launch link. This crate is therefore a **receive-only**
//! adapter: it turns the links NSH delivers into [`nexum_core::DeepLinkEvent`]s
//! on a [`DeepLinkHub`] and maps NSH's [`AppLinks`] to a [`nexum_core::Config`].
//!
//! It never registers anything with the OS and never depends on
//! `nexum-platform`; an NSH app must not call `nexum_platform::init` or
//! `nexum_platform::register`.
//!
//! # Example
//!
//! ```no_run
//! use nexum_nsh::{install, Source};
//! use nsh_core::url_scheme::AppLinks;
//! # let links = AppLinks::default();
//!
//! let installation = install(&links).expect("the app claims a scheme");
//! nsh_core::prelude::spawn(installation.listener);
//! while let Some(event) = installation.handle.try_recv_event() {
//!     let _ = (event.url, event.source == Source::System);
//! }
//! ```

#![forbid(unsafe_code)]

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use async_channel::Sender;
use nsh_core::prelude::{app_url, next_url_scheme_open};
use nsh_core::url_scheme::AppLinks;

pub use nexum_core::{
    AppLink, Config, DeepLinkEvent, DeepLinkHandle, DeepLinkHub, Error, Result, Source,
};

#[cfg(feature = "navi")]
mod navi;
#[cfg(feature = "navi")]
pub use navi::location_from;

/// Builds the nexum [`Config`] from the links NSH read from `nsh.json`:
/// the URL schemes and the web links (host plus path prefixes).
///
/// This is the only source of schemes for an NSH app: the same `AppLinks`
/// is what NSH filters incoming URLs with, so a hand-written config could
/// only diverge from it. The result is not validated here; validate it with
/// [`Config::validate`] (or let [`install`] do it).
#[must_use]
pub fn config_from_links(links: &AppLinks) -> Config {
    Config::new(links.schemes().iter().cloned()).with_app_links(
        links
            .web()
            .iter()
            .map(|link| AppLink::new(link.host(), link.paths().to_vec())),
    )
}

/// Tracks the one `open` that repeats the launch URL [`app_url`] already
/// reported, so a cold-start link is delivered once instead of twice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchDedup {
    pending: Option<String>,
}

impl LaunchDedup {
    /// Creates a dedup with nothing to swallow.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Arms the dedup with the launch URL read from `app_url()`.
    pub fn arm(&mut self, url: impl Into<String>) {
        self.pending = Some(url.into());
    }

    /// Whether a launch URL is still waiting for its duplicate `open`.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether an `open` URL should be forwarded: `false` when it duplicates
    /// the armed launch URL. Only the first `open` after startup can be the
    /// duplicate, so the dedup disarms either way.
    pub fn accept_open(&mut self, url: &str) -> bool {
        let duplicate = self.pending.as_deref() == Some(url);
        self.pending = None;
        !duplicate
    }
}

/// Relays NSH links into `sender` until the channel is closed.
///
/// [`app_url`] is read once: on native platforms that is the link that
/// launched the app (when the runner already had it), on the web it is the
/// page's own address. It is pushed as a launch event
/// ([`Source::CommandLine`]), then the first `open` equal to it is dropped
/// because NSH delivers the launch link twice (as the address and as the
/// first `open`). Every later `open` is pushed as [`Source::System`].
///
/// The NSH futures are parameters so the loop is testable without an NSH
/// runtime.
pub async fn pump<A, O>(sender: Sender<DeepLinkEvent>, launch: A, mut next_open: impl FnMut() -> O)
where
    A: Future<Output = Option<String>>,
    O: Future<Output = String>,
{
    let mut dedup = LaunchDedup::new();
    if let Some(url) = launch.await {
        dedup.arm(&url);
        push(&sender, DeepLinkEvent::new(url, Source::CommandLine));
    }
    loop {
        if sender.is_closed() {
            return;
        }
        let url = next_open().await;
        if dedup.accept_open(&url) {
            push(&sender, DeepLinkEvent::new(url, Source::System));
        }
    }
}

fn push(sender: &Sender<DeepLinkEvent>, event: DeepLinkEvent) {
    // The hub keeps its own receiver alive; a full bounded queue drops the
    // event rather than parking the engine thread.
    sender.try_send(event).ok();
}

/// Future that relays NSH's deep links into a [`DeepLinkHub`].
///
/// Created by [`listen`] (or [`install`]) and meant to be spawned on the NSH
/// executor: `nsh_core::spawn(nexum_nsh::listen(&hub))`. It completes when
/// the hub is gone.
pub struct NshListener {
    inner: Pin<Box<dyn Future<Output = ()>>>,
}

impl std::fmt::Debug for NshListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NshListener").finish_non_exhaustive()
    }
}

impl Future for NshListener {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.get_mut().inner.as_mut().poll(cx)
    }
}

/// Creates a listener that pushes every NSH deep link into `hub`.
///
/// Must be called from inside the NSH engine (it asks NSH for the app's
/// address and subscribes to `open`), then spawned with
/// `nsh_core::prelude::spawn`.
#[must_use]
pub fn listen(hub: &DeepLinkHub) -> NshListener {
    NshListener {
        inner: Box::pin(pump(hub.sender(), app_url(), next_url_scheme_open)),
    }
}

/// What [`install`] hands back: a private hub, its consumer handle and the
/// listener to spawn.
#[derive(Debug)]
pub struct Installation {
    /// The hub the listener pushes into.
    pub hub: DeepLinkHub,
    /// The consumer handle for incoming events.
    pub handle: DeepLinkHandle,
    /// The future to spawn on the NSH executor.
    pub listener: NshListener,
}

/// Installs a local hub, a consumer handle and the NSH listener for `links`.
///
/// This never touches the global hub of `nexum-platform` and never registers
/// anything with the OS: NSH's runner owns registration.
///
/// # Errors
///
/// Returns [`Error::NoSchemes`] when `links` claims no scheme (an NSH app
/// with an empty `schemes` list cannot receive links), and the other
/// validation errors of [`Config::validate`] when a mapped link is invalid.
pub fn install(links: &AppLinks) -> Result<Installation> {
    config_from_links(links).validate()?;
    let hub = DeepLinkHub::new();
    let handle = hub.handle();
    let listener = listen(&hub);
    Ok(Installation {
        hub,
        handle,
        listener,
    })
}

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use nsh_core::url_scheme::{AppLinks, WebLink};

    use super::*;

    fn links() -> AppLinks {
        AppLinks::new(
            vec!["myapp".to_owned(), "my-app".to_owned()],
            vec![
                WebLink::new("example.com", ["/orders/*"]).expect("valid web link"),
                WebLink::new("*.example.org", [] as [&str; 0]).expect("valid web link"),
            ],
        )
    }

    fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        let mut cx = Context::from_waker(Waker::noop());
        future.poll(&mut cx)
    }

    #[test]
    fn config_from_links_maps_schemes_and_web_links() {
        let config = config_from_links(&links());
        assert_eq!(config.schemes, ["myapp", "my-app"]);
        assert_eq!(
            config.app_links,
            [
                AppLink::new("example.com", ["/orders/*"]),
                AppLink::new("*.example.org", [] as [&str; 0]),
            ]
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn config_from_links_of_empty_links_is_rejected_by_install() {
        let config = config_from_links(&AppLinks::default());
        assert_eq!(config.schemes, Vec::<String>::new());
        assert_eq!(config.app_links, Vec::new());
        assert!(matches!(config.validate(), Err(Error::NoSchemes)));
    }

    #[test]
    fn dedup_swallows_only_the_first_open_equal_to_the_launch_url() {
        let mut dedup = LaunchDedup::new();
        assert!(!dedup.is_armed());
        dedup.arm("myapp://cold");
        assert!(dedup.is_armed());
        assert!(!dedup.accept_open("myapp://cold"));
        assert!(!dedup.is_armed());
        // A later real open of the same URL is a new event.
        assert!(dedup.accept_open("myapp://cold"));
    }

    #[test]
    fn dedup_disarms_on_a_different_first_open() {
        let mut dedup = LaunchDedup::new();
        dedup.arm("myapp://cold");
        assert!(dedup.accept_open("myapp://warm"));
        assert!(dedup.accept_open("myapp://cold"));
    }

    #[test]
    fn pump_seeds_the_launch_url_then_dedups_the_first_open() {
        let hub = DeepLinkHub::new();
        let handle = hub.handle();
        let (tx, rx) = async_channel::bounded::<String>(8);
        tx.try_send("myapp://cold".to_owned()).expect("queued");
        tx.try_send("myapp://warm".to_owned()).expect("queued");
        tx.try_send("myapp://cold".to_owned()).expect("queued");

        let mut future = Box::pin(pump(
            hub.sender(),
            std::future::ready(Some("myapp://cold".to_owned())),
            move || {
                let rx = rx.clone();
                async move {
                    match rx.recv().await {
                        Ok(url) => url,
                        Err(_) => std::future::pending().await,
                    }
                }
            },
        ));
        for _ in 0..10 {
            let _ = poll_once(future.as_mut());
        }
        drop(future);

        assert_eq!(
            handle.drain_events(),
            [
                DeepLinkEvent::new("myapp://cold", Source::CommandLine),
                DeepLinkEvent::new("myapp://warm", Source::System),
                DeepLinkEvent::new("myapp://cold", Source::System),
            ]
        );
        drop(tx);
    }

    #[test]
    fn pump_without_a_launch_url_forwards_every_open() {
        let hub = DeepLinkHub::new();
        let handle = hub.handle();
        let (tx, rx) = async_channel::bounded::<String>(4);
        tx.try_send("myapp://a".to_owned()).expect("queued");

        let mut future = Box::pin(pump(hub.sender(), std::future::ready(None), move || {
            let rx = rx.clone();
            async move {
                match rx.recv().await {
                    Ok(url) => url,
                    Err(_) => std::future::pending().await,
                }
            }
        }));
        for _ in 0..10 {
            let _ = poll_once(future.as_mut());
        }
        drop(future);

        assert_eq!(
            handle.drain_events(),
            [DeepLinkEvent::new("myapp://a", Source::System)]
        );
        drop(tx);
    }

    #[test]
    fn pump_ends_once_the_hub_is_gone() {
        let hub = DeepLinkHub::new();
        let sender = hub.sender();
        drop(hub);

        let mut future = Box::pin(pump(sender, std::future::ready(None), || {
            std::future::pending::<String>()
        }));
        assert!(matches!(poll_once(future.as_mut()), Poll::Ready(())));
    }
}
