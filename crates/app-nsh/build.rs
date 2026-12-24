use std::env;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RELEASE_TAG");
    let tag = env::var("RELEASE_TAG").unwrap_or_default();
    let version = match tag.trim() {
        "" => env!("CARGO_PKG_VERSION"),
        version => version,
    };
    println!("cargo:rustc-env=SB_APP_VERSION={version}");
}
