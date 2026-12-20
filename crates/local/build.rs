//! Embed only the four files referenced by the current Vite build. Never
//! publish the dist directory itself (it can also contain stale builds/maps).
use std::{env, fs, io, path::Path};

fn check(path: &Path, directory: bool) -> io::Result<()> {
    let info = path.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        assert_eq!(info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT, 0);
    }
    // symlink_metadata does not follow a link at this path component.
    assert!(if directory {
        info.is_dir()
    } else {
        info.is_file()
    });
    Ok(())
}

fn reference<'a>(document: &'a str, name: &str, ext: &str) -> &'a str {
    let prefix = format!("/assets/{name}-");
    let suffix = format!(".{ext}");
    document
        .split(['"', '\''])
        .find(|url| {
            url.strip_prefix(&prefix)
                .and_then(|file| file.strip_suffix(&suffix))
                .is_some_and(|hash| {
                    hash.len() == 8
                        && hash
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                })
        })
        .expect("missing Vite asset or unexpected filename")
}

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-env-changed=THOUSANDPONDS_LOCAL_BUILD");
    let build = env::var("THOUSANDPONDS_LOCAL_BUILD").unwrap_or_else(|_| "development".into());
    assert!(
        !build.is_empty()
            && build.len() <= 96
            && build
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-/".contains(&b))
    );
    println!("cargo:rustc-env=PONDS_BUILD_ID={build}");

    let desktop = Path::new("../../desktop");
    let dist = desktop.join("dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    let output = Path::new(&env::var_os("OUT_DIR").unwrap()).join("assets.rs");
    check(desktop, true)?;
    match check(&dist, true) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // A clean checkout can still build/test the executor without Node.
            return fs::write(output, "&[]");
        }
        result => result?,
    }
    check(&dist.join("assets"), true)?;
    let mut entries = String::from("&[\n");
    let mut embed = |url: &str, mime: &str| -> io::Result<String> {
        let path = dist.join(&url[1..]);
        check(&path, false)?;
        entries.push_str(&format!(
            r#"({url:?}, {mime:?}, include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../desktop/dist", {url:?}))),"#
        ));
        fs::read_to_string(path)
    };
    let html = embed("/index.html", "text/html; charset=utf-8")?;
    let js = embed(
        reference(&html, "index", "js"),
        "text/javascript; charset=utf-8",
    )?;
    embed(reference(&html, "index", "css"), "text/css; charset=utf-8")?;
    embed(reference(&js, "logo", "svg"), "image/svg+xml")?;
    entries.push(']');
    fs::write(output, entries)
}
