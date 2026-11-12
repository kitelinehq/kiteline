// Rebuild when the embedded web app changes (rust-embed does not tell cargo in release builds).
fn main() {
    println!("cargo:rerun-if-changed=../../web");
    for f in
        ["index.html", "app.js", "styles.css", "sw.js", "manifest.webmanifest", "icon.svg", "icon-180.png", "icon-192.png", "icon-512.png"]
    {
        println!("cargo:rerun-if-changed=../../web/{f}");
    }
}
