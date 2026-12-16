use std::env;
use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    // Pin discovery to Maki itself, even if the source archive is unpacked in another repo.
    let output = Command::new("git")
        .arg("--git-dir=../.git")
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}

fn git_commit() -> Option<String> {
    if !Path::new("../.git").exists() {
        return None;
    }
    let watch = |name: &str| {
        if let Some(path) = git(&["rev-parse", "--git-path", name]) {
            println!("cargo::rerun-if-changed={path}");
        }
    };
    watch("HEAD");
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"])
        && let Some(path) = git(&["rev-parse", "--git-path", &branch])
    {
        if Path::new(&path).exists() {
            println!("cargo::rerun-if-changed={path}");
        } else {
            watch("packed-refs");
            watch("refs/heads");
        }
    }
    git(&["rev-parse", "--verify", "HEAD"])
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=MAKI_BUILD_COMMIT");
    let commit = env::var("MAKI_BUILD_COMMIT")
        .ok()
        .or_else(git_commit)
        .filter(|sha| {
            matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .unwrap_or_default();
    println!("cargo::rustc-env=MAKI_BUILD_COMMIT={commit}");
    println!("cargo::rustc-check-cfg=cfg(release_profile)");
    if env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo::rustc-cfg=release_profile");
    }
}
