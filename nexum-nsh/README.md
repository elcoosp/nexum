# nexum-nsh

Native Shell ([NSH](https://nsh.dev)) adapter for [nexum](../README.md) deep
linking.

NSH owns the whole deep-link chain — `nsh.json` declaration (`schemes`,
`links`, `handoff`), OS registration by the runners, URL filtering, the
16-link pre-listener queue and the cold-start launch link. This crate is a
**receive-only** bridge: NSH's links become `nexum_core::DeepLinkEvent`s on a
`DeepLinkHub`, and NSH's `AppLinks` become a `nexum_core::Config`.

It never registers anything with the OS and does not depend on
`nexum-platform`. Do not call `nexum_platform::init` or
`nexum_platform::register` from an NSH app.

## Example

```rust,ignore
use nexum_nsh::{install, Source};
use nsh_core::url_scheme::AppLinks;

let installation = install(&links)?; // `links`: the app's AppLinks
nsh_core::prelude::spawn(installation.listener);
// Consume `installation.handle` (async, blocking or Stream).
```

With the `navi` feature, `location_from(&links, url)` gives a rebased
`navi_router_core::Location` (`myapp://orders/42` → `/orders/42`).
