use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
};

const STAMP: &str = "sha256";
const MANIFEST: &str = "shader_manifest.rs";
type Artifacts = Vec<(PathBuf, Vec<u8>)>;

fn main() {
    run().expect("failed to prepare Cantus shaders");
}

fn run() -> io::Result<()> {
    let package = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR"));
    let workspace = package.join("../..");
    let shaders = package.join("shaders");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));

    let mut inputs = Sha256::new();
    for path in
        ["Cargo.toml", "Cargo.lock", "crates/cantus/Cargo.toml", "crates/cantus/build.rs", "crates/cantus/src/render"]
    {
        hash_input(&workspace, Path::new(path), &mut inputs)?;
    }
    for krate in ["isthmus", "isthmus_2d", "isthmus_abi", "isthmus_build", "isthmus_macros", "isthmus_syntax"] {
        for path in ["Cargo.toml", "src"] {
            hash_input(&workspace, &Path::new("crates").join(krate).join(path), &mut inputs)?;
        }
    }

    println!("cargo:rerun-if-changed={}", shaders.display());
    let artifacts = current_shaders(&shaders, &inputs);
    #[cfg(feature = "rebuild-shaders")]
    let artifacts = artifacts.map_or_else(|| regenerate(&shaders, &output, &inputs), Ok)?;
    #[cfg(not(feature = "rebuild-shaders"))]
    let artifacts = artifacts.ok_or_else(|| {
        io::Error::other("Cantus shaders are missing or stale. Run `just cantus` inside `nix develop`.")
    })?;
    for (name, bytes) in artifacts {
        write_if_changed(&output.join(name), &bytes)?;
    }
    Ok(())
}

fn current_shaders(dir: &Path, inputs: &Sha256) -> Option<Artifacts> {
    let expected = fs::read_to_string(dir.join(STAMP)).ok()?;
    let artifacts = read_shaders(dir).ok()?;
    (artifacts.iter().any(|(name, _)| name == Path::new(MANIFEST)) && expected == fingerprint(inputs, &artifacts))
        .then_some(artifacts)
}

fn hash_input(root: &Path, relative: &Path, hash: &mut Sha256) -> io::Result<()> {
    // These modules are compiled only into the host renderer, never into the shipped SPIR-V.
    if relative == Path::new("crates/isthmus/src/host") || relative == Path::new("crates/isthmus/src/image/host.rs") {
        return Ok(());
    }
    let path = root.join(relative);
    println!("cargo:rerun-if-changed={}", path.display());
    if path.is_dir() {
        for name in sorted_entries(&path)? {
            hash_input(root, &relative.join(name), hash)?;
        }
    } else {
        hash_file(hash, relative, &fs::read(path)?);
    }
    Ok(())
}

fn hash_file(hash: &mut Sha256, name: &Path, contents: &[u8]) {
    let name = name.as_os_str().as_encoded_bytes();
    hash.update((name.len() as u64).to_le_bytes());
    hash.update(name);
    hash.update((contents.len() as u64).to_le_bytes());
    hash.update(contents);
}

fn sorted_entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| PathBuf::from(entry.file_name())))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    Ok(names)
}

fn shader_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut names = sorted_entries(dir)?;
    names.retain(|name| name == Path::new(MANIFEST) || name.extension().is_some_and(|ext| ext == "spv"));
    Ok(names)
}

fn read_shaders(dir: &Path) -> io::Result<Artifacts> {
    shader_files(dir)?.into_iter().map(|name| fs::read(dir.join(&name)).map(|bytes| (name, bytes))).collect()
}

fn fingerprint(inputs: &Sha256, artifacts: &[(PathBuf, Vec<u8>)]) -> String {
    let mut hash = inputs.clone();
    for (name, bytes) in artifacts {
        hash_file(&mut hash, name, bytes);
    }
    let mut stamp = String::with_capacity(65);
    for byte in hash.finalize() {
        write!(stamp, "{byte:02x}").expect("writing to a String cannot fail");
    }
    stamp.push('\n');
    stamp
}

fn write_if_changed(path: &Path, contents: &[u8]) -> io::Result<()> {
    if !fs::read(path).is_ok_and(|current| current == contents) {
        fs::write(path, contents)?;
    }
    Ok(())
}

#[cfg(feature = "rebuild-shaders")]
fn regenerate(shaders: &Path, output: &Path, inputs: &Sha256) -> io::Result<Artifacts> {
    let scratch = tempfile::tempdir_in(output)?;
    isthmus_build::build_to("src/render/mod.rs", scratch.path())
        .map_err(|error| io::Error::other(format!("{error:#}")))?;
    let artifacts = read_shaders(scratch.path())?;
    let stamp = fingerprint(inputs, &artifacts);

    fs::create_dir_all(shaders)?;
    for (name, bytes) in &artifacts {
        write_if_changed(&shaders.join(name), bytes)?;
    }
    for name in shader_files(shaders)? {
        if artifacts.binary_search_by(|(artifact, _)| artifact.cmp(&name)).is_err() {
            match fs::remove_file(shaders.join(name)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    write_if_changed(&shaders.join(STAMP), stamp.as_bytes())?;
    Ok(artifacts)
}
