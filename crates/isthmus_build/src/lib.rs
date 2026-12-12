//! Extracts inline Rust shaders and builds their SPIR-V manifest.
#![expect(clippy::wildcard_enum_match_arm, reason = "syn's syntax enums are non-exhaustive")]
use anyhow::{Context as _, Result, bail};
use cargo::{Consumer, directive, write_if_changed};
use isthmus_syntax::shader::module_filename;
use quote::{format_ident, quote};
use spirv_builder::{Capability, ModuleResult, SpirvBuilder, SpirvMetadata};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    path::{Path, PathBuf},
};

mod cargo;
mod diagnostics;
mod generate;
mod manifest;

/// Extracts shaders from a Rust source module.
pub fn build(source: &str) -> Result<()> {
    build_to(source, Path::new(&env::var("OUT_DIR")?))
}

/// Extracts shaders and writes the modules and manifest to an existing directory.
pub fn build_to(source: &str, output: &Path) -> Result<()> {
    let consumer = Consumer::discover()?;
    let name = format_ident!("{}", consumer.isthmus_name()?);
    let isthmus = quote!(::#name);
    let source = consumer.directory.join(source);
    let generated =
        generate::generate(&source, consumer.module_path(&source)?, &isthmus).map_err(anyhow::Error::msg)?;

    let cache = consumer.cache()?;
    let shader_crate = cache.join("source");
    fs::create_dir_all(&shader_crate)?;
    let lockfile = File::options().write(true).create(true).truncate(false).open(cache.join("build.lock"))?;
    lockfile.lock()?;
    write_if_changed(&shader_crate.join("Cargo.toml"), &manifest::render(&consumer, &generated.identifiers)?)?;
    generate::split::write(&shader_crate.join("lib.rs"), &generated.source)?;
    let workspace = &consumer.metadata.workspace_root;
    let lock = workspace.join("Cargo.lock");
    let workspace_lock = fs::read(&lock)?;
    let previous_lock = cache.join("workspace.lock");
    let shader_lock = shader_crate.join("Cargo.lock");
    // Cargo prunes the seed lockfile to the generated dependency graph. Replacing
    // that result every build invalidates the next Cargo run's inputs.
    if !shader_lock.is_file() || !fs::read(&previous_lock).is_ok_and(|previous| previous == workspace_lock) {
        write_if_changed(&shader_lock, &workspace_lock)?;
    }
    for watched in [workspace.join("Cargo.toml"), lock, consumer.package.manifest_path.clone()] {
        directive(format_args!("rerun-if-changed={watched}"));
    }

    let modules = compile(&shader_crate, &cache)?;
    write_if_changed(&previous_lock, &workspace_lock)?;
    let entries: Vec<_> =
        generated.shaders.iter().flat_map(|shader| [shader.vertex_entry(), shader.fragment_entry()]).collect();
    for entry in entries {
        let module = modules.get(&entry).with_context(|| format!("shader entry {entry} was not exported"))?;
        let binary = fs::read(module).with_context(|| format!("read {}", module.display()))?;
        write_if_changed(&output.join(module_filename(&entry)), binary)?;
    }
    // Sorted by name, so that drawing finds a shader by binary search.
    let mut sorted: Vec<_> = generated.shaders.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let metadata = sorted.into_iter().map(|shader| shader.metadata(&isthmus));
    let manifest = syn::parse2(quote! {
        use #isthmus::{Blend, __private::ShaderEntry};
        pub(super) const SHADERS: &[ShaderEntry] = &[#(#metadata),*];
    })?;
    let manifest = prettyplease::unparse(&manifest);
    write_if_changed(&output.join("shader_manifest.rs"), manifest)
}

/// Builds the shader crate with Rust-GPU into one SPIR-V module per entry point.
fn compile(shader_crate: &Path, cache: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut builder = SpirvBuilder::new(shader_crate, "spirv-unknown-vulkan1.4")
        .deny_warnings(true)
        .multimodule(true)
        // Rust-GPU can emit temporary logical pointers that spirv-opt removes.
        .relax_logical_pointer(true)
        .capability(Capability::ShaderNonUniform)
        .capability(Capability::SampledImageArrayNonUniformIndexing)
        .capability(Capability::RuntimeDescriptorArray)
        .target_dir_path(cache.join("target"))
        .spirv_metadata(SpirvMetadata::None);
    builder.build_script.dependency_info = Some(true);
    builder.build_script.forward_rustc_warnings = Some(false);
    builder.build_script.cargo_color_always = Some(false);
    let build = diagnostics::compile(shader_crate, || builder.build().context("Rust-GPU shader build failed"))?;
    let ModuleResult::MultiModule(modules) = build.module else {
        bail!("Rust-GPU did not produce per-entry shader modules");
    };
    Ok(modules)
}
