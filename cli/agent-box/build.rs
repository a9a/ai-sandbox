use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("missing CARGO_MANIFEST_DIR");
    let repository_dir = Path::new(&manifest_dir).join("../..");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("missing OUT_DIR"));

    write_asset_table(
        &repository_dir,
        "instructions",
        |path| path.extension().is_some_and(|extension| extension == "md"),
        Required::Yes,
        &out_dir.join("instruction_assets.rs"),
    );
    write_asset_table(
        &repository_dir,
        "skills",
        |_| true,
        // Skills are optional local additions and may be absent from a checkout.
        Required::No,
        &out_dir.join("skill_assets.rs"),
    );
}

#[derive(PartialEq)]
enum Required {
    Yes,
    No,
}

fn write_asset_table(
    repository_dir: &Path,
    directory_name: &str,
    include: fn(&Path) -> bool,
    required: Required,
    output_path: &Path,
) {
    let directory = repository_dir.join(directory_name);
    let mut paths = Vec::new();
    if required == Required::Yes || directory.is_dir() {
        collect_paths(&directory, &directory, include, &mut paths);
    }
    paths.sort();

    println!("cargo:rerun-if-changed={}", directory.display());
    for path in &paths {
        println!("cargo:rerun-if-changed={}", directory.join(path).display());
    }

    let assets = paths
        .iter()
        .map(|path| {
            let path = path.to_string_lossy().replace('\\', "/");
            format!(
                "    Asset {{ path: \"{directory_name}/{path}\", contents: include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../{directory_name}/{path}\")) }},\n"
            )
        })
        .collect::<String>();
    fs::write(output_path, format!("&[\n{assets}]"))
        .unwrap_or_else(|error| panic!("cannot write {}: {error}", output_path.display()));
}

fn collect_paths(
    root: &Path,
    directory: &Path,
    include: fn(&Path) -> bool,
    paths: &mut Vec<PathBuf>,
) {
    let entries = fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()));
    for entry in entries {
        let path = entry
            .unwrap_or_else(|error| panic!("cannot read entry in {}: {error}", directory.display()))
            .path();
        if path.is_dir() {
            collect_paths(root, &path, include, paths);
        } else if include(&path) {
            paths.push(
                path.strip_prefix(root)
                    .expect("asset outside root")
                    .to_path_buf(),
            );
        }
    }
}
