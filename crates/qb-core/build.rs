use std::{env, path::Path, process::Command};

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(())?;
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}

fn revision(root: &Path) -> Option<String> {
    // 내보낸 소스가 다른 저장소 안에 있어도 부모의 커밋을 가져오지 않는다.
    if !root.join(".git").exists() {
        return None;
    }
    let watch = |name: &str| {
        let path = git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-path", name],
        )?;
        if Path::new(&path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
        Some(())
    };
    watch("HEAD")?;
    if let Some(branch) = git(root, &["symbolic-ref", "-q", "HEAD"]) {
        watch(&branch)?;
        watch("packed-refs")?;
    }
    let hash = git(root, &["rev-parse", "--verify", "HEAD"])?;
    if !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut args = vec!["--no-optional-locks", "status", "--porcelain", "--"];
    for path in [
        "Cargo.toml",
        "Cargo.lock",
        "crates",
        "build-support",
        "vendor",
        ".cargo",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(path).display());
        args.push(path);
    }
    let status = git(root, &args)?;
    let suffix = if status.is_empty() { "" } else { ".dirty" };
    Some(format!("{}{suffix}", &hash[..8]))
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let mut version = env::var("CARGO_PKG_VERSION").unwrap();
    if version.ends_with("-dev") {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        version.push('+');
        version.push_str(&revision(&root).unwrap_or_else(|| "unknown".into()));
    }
    println!("cargo:rustc-env=QB_BUILD_VERSION={version}");
}
