use std::env;
use std::fs;
use std::path::Path;

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("missing CARGO_MANIFEST_DIR");
    let instructions_dir = Path::new(&manifest_dir).join("../../instructions");
    let mut paths = Vec::new();
    collect_instruction_paths(&instructions_dir, &instructions_dir, &mut paths);
    paths.sort();

    println!("cargo:rerun-if-changed={}", instructions_dir.display());
    for path in &paths {
        println!(
            "cargo:rerun-if-changed={}",
            instructions_dir.join(path).display()
        );
    }

    let assets = paths
        .iter()
        .map(|path| {
            let path = path.to_string_lossy().replace('\\', "/");
            format!(
                "    Asset {{ path: \"instructions/{path}\", contents: include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../instructions/{path}\")) }},\n"
            )
        })
        .collect::<String>();
    let output = format!("&[\n{assets}]");
    fs::write(
        Path::new(&env::var("OUT_DIR").expect("missing OUT_DIR")).join("instruction_assets.rs"),
        output,
    )
    .expect("cannot write generated instruction assets");
}

fn collect_instruction_paths(root: &Path, directory: &Path, paths: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(directory).expect("cannot read instructions directory") {
        let entry = entry.expect("cannot read instruction directory entry");
        let path = entry.path();
        if path.is_dir() {
            collect_instruction_paths(root, &path, paths);
        } else if path.extension().is_some_and(|extension| extension == "md") {
            paths.push(
                path.strip_prefix(root)
                    .expect("instruction outside root")
                    .to_path_buf(),
            );
        }
    }
}
