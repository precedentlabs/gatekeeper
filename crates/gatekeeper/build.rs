//! Checks that the web UI, which `src/web.rs` embeds, has been built.

use std::path::Path;

/// Also `folder` of `Dist` in `src/web.rs`.
const DIST: &str = "../../ui/web/dist";

fn main() {
    // A folder counts as changed when a file in it does. A missing one makes this run every time.
    println!("cargo::rerun-if-changed={DIST}");
    if !Path::new(DIST).join("index.html").is_file() {
        println!(
            "cargo::error=The web UI is not built. Run this in the root of the repository first: \
             npm ci --ignore-scripts --prefix ui && npm run build --prefix ui"
        );
    }
}
