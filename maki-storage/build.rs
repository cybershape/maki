use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(release_profile)");
    if env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo::rustc-cfg=release_profile");
    }
}
