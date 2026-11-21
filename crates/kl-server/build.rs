// Rebuild when the embedded web app changes (rust-embed does not tell cargo in release builds).
fn main() {
    println!("cargo:rerun-if-changed=../../web");
    println!("cargo:rerun-if-changed=../../web/fonts");
    for f in [
        "index.html",
        "app.js",
        "styles.css",
        "sw.js",
        "manifest.webmanifest",
        "icon.svg",
        "icon-180.png",
        "icon-192.png",
        "icon-512.png",
        "fonts/schibsted-grotesk-latin-wght-normal.woff2",
        "fonts/schibsted-grotesk-latin-ext-wght-normal.woff2",
        "fonts/commit-mono-latin-400-normal.woff2",
        "fonts/SchibstedGrotesk-OFL.txt",
        "fonts/CommitMono-OFL.txt",
    ] {
        println!("cargo:rerun-if-changed=../../web/{f}");
    }
}
