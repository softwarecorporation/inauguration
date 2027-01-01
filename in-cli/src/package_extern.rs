use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::core_ir::Decl;
use crate::in_lang_parse::InExternBinding;
use crate::in_lang_parse::surface::binding_decl;
use crate::package_lock::PackageLock;
use crate::package_manifest::{
    PackageDependency, PackageManifest, PackageSemanticImport, resolve_dependency_install_path,
};
use crate::package_runtime::load_installed_metadata;

pub fn extern_language_for_ecosystem(ecosystem: &str) -> &'static str {
    match ecosystem {
        "cargo" => "rust",
        "npm" => "js",
        "pypi" => "python",
        "go" => "go",
        "composer" => "php",
        "nuget" => "dotnet",
        "gem" => "ruby",
        "hex" => "elixir",
        "v" => "v",
        _ => "package",
    }
}

pub fn load_installed_exports(install_path: &Path) -> Vec<String> {
    load_installed_metadata(install_path)
        .map(|metadata| metadata.exports)
        .unwrap_or_default()
}

pub fn export_symbols_for_resolved_import(
    import: &PackageSemanticImport,
    package_root: &Path,
    manifest: &PackageManifest,
    lock: Option<&PackageLock>,
) -> Vec<String> {
    let Some(dependency_key) = import.dependency.as_ref() else {
        return Vec::new();
    };
    let Some(dependency) = manifest.dependencies.get(dependency_key) else {
        return Vec::new();
    };
    let Some(install_path) =
        resolve_dependency_install_path(package_root, dependency_key, dependency, lock)
    else {
        return Vec::new();
    };
    load_installed_exports(&install_path)
}

pub fn package_import_bindings_for_semantic_import(
    import: &str,
    package_root: &Path,
    manifest: &PackageManifest,
    lock: Option<&PackageLock>,
) -> Vec<InExternBinding> {
    let Some((dependency_key, dependency)) = resolved_dependency(import, manifest) else {
        return Vec::new();
    };
    bindings_for_dependency(package_root, &dependency_key, dependency, lock)
}

/// The dependency a semantic import resolves to in `manifest`.
fn resolved_dependency<'a>(
    import: &str,
    manifest: &'a PackageManifest,
) -> Option<(String, &'a PackageDependency)> {
    let resolved =
        crate::package_manifest::resolve_semantic_imports(&[import.to_string()], Some(manifest));
    let resolved = resolved.into_iter().next()?;
    if resolved.status != "resolved" {
        return None;
    }
    let dependency_key = resolved.dependency?;
    let dependency = manifest.dependencies.get(&dependency_key)?;
    Some((dependency_key, dependency))
}

/// What a semantic import resolves to: the directory of a package that
/// Inauguration compiles itself, or else the import as written. Two files that
/// import the same package name under different manifests get different
/// identities and cannot share a declaration.
pub fn package_identity(
    import: &str,
    package_root: &Path,
    manifest: &PackageManifest,
    lock: Option<&PackageLock>,
) -> Option<String> {
    let (dependency_key, dependency) = resolved_dependency(import, manifest)?;
    let install_path =
        resolve_dependency_install_path(package_root, &dependency_key, dependency, lock)?;
    let compiled = crate::package_ref::package_ref_for_dependency(&dependency_key, dependency)
        .is_some_and(|package_ref| {
            package_ref.ecosystem == "npm"
                && !install_path
                    .join(crate::package_discover::PACKAGE_ADAPTER_FILE)
                    .is_file()
        });
    if compiled {
        install_path
            .canonicalize()
            .ok()
            .map(|path| path.display().to_string())
            .or_else(|| Some(install_path.display().to_string()))
    } else {
        Some(import.to_string())
    }
}

/// The declarations a resolved semantic import adds to an `.in` module whose
/// own declarations are `caller_decls`.
///
/// An npm package without an adapter is compiled by Inauguration itself (see
/// [`crate::package_js`]). Only explicit adapters supply string invocation bodies.
pub fn package_import_decls_for_semantic_import(
    import: &str,
    package_root: &Path,
    manifest: &PackageManifest,
    lock: Option<&PackageLock>,
    caller_decls: &[Decl],
) -> Result<Vec<Decl>, String> {
    let mut adapters = AdapterImports::default();
    let mut decls = import_decls(
        import,
        package_root,
        manifest,
        lock,
        caller_decls,
        &mut adapters,
    )?;
    if adapters.needs_helpers {
        decls.extend(crate::package_runtime::string_adapter_builtins());
    }
    Ok(decls)
}

#[derive(Default)]
pub(crate) struct AdapterImports {
    pub needs_helpers: bool,
    pub reserved_intrinsics: HashSet<String>,
}

// When merging files, the caller adds the helpers once for the entire graph.
pub(crate) fn import_decls(
    import: &str,
    package_root: &Path,
    manifest: &PackageManifest,
    lock: Option<&PackageLock>,
    caller_decls: &[Decl],
    adapters: &mut AdapterImports,
) -> Result<Vec<Decl>, String> {
    let Some((dependency_key, dependency)) = resolved_dependency(import, manifest) else {
        return Ok(Vec::new());
    };
    let Some(install_path) =
        resolve_dependency_install_path(package_root, &dependency_key, dependency, lock)
    else {
        return Ok(Vec::new());
    };
    let is_adapter = install_path
        .join(crate::package_discover::PACKAGE_ADAPTER_FILE)
        .is_file();
    let package_ref = crate::package_ref::package_ref_for_dependency(&dependency_key, dependency);
    if let Some(package_ref) = package_ref
        && package_ref.ecosystem == "npm"
        && !is_adapter
    {
        return crate::package_js::npm_package_functions(
            &install_path,
            &package_ref.name,
            caller_decls,
        );
    }
    let bindings = bindings_for_install_path(&install_path, &dependency_key, dependency);
    if !is_adapter {
        return Ok(bindings.iter().map(binding_decl).collect());
    }
    let mut imported = manifest.clone();
    imported
        .dependencies
        .retain(|key, _| key == &dependency_key);
    let runtimes =
        crate::package_runtime::collect_package_exports_for_manifest(package_root, &imported, lock);
    // Bindings omit unsupported parameters; runtimes omit missing invocations.
    // Neither omission should give a built-in the package's name.
    adapters.reserved_intrinsics.extend(
        runtimes
            .keys()
            .chain(bindings.iter().map(|binding| &binding.name))
            .filter(|name| crate::core_ir_verifier::is_intrinsic(name))
            .cloned(),
    );
    let mut decls = Vec::with_capacity(bindings.len());
    for binding in &bindings {
        let Some(runtime) = runtimes.get(&binding.name) else {
            eprintln!(
                "[package-extern] warning: skipping adapter without an invocation for {import}::{}",
                binding.name
            );
            continue;
        };
        let mut decl = binding_decl(binding);
        if !crate::package_runtime::lower_string_adapter(&mut decl, runtime)? {
            eprintln!(
                "[package-extern] warning: skipping unsupported adapter signature for {import}::{}",
                binding.name
            );
            continue;
        }
        adapters.needs_helpers = true;
        decls.push(decl);
    }
    Ok(decls)
}

pub fn package_import_bindings_for_source(source_path: &Path) -> Vec<InExternBinding> {
    let Ok((root, manifest)) =
        crate::package_manifest::load_package_manifest_from_source(source_path)
    else {
        return Vec::new();
    };
    let lock = crate::package_lock::discover_package_lock(&root.root)
        .and_then(|lock_root| crate::package_lock::load_package_lock(&lock_root.lock_path).ok());
    let source_text = match fs::read_to_string(source_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "[package-extern] warning: cannot read {}: {e}",
                source_path.display()
            );
            return Vec::new();
        }
    };
    let Ok(surface) = crate::in_lang_parse::parse_in_surface_info(&source_text) else {
        return Vec::new();
    };
    let mut bindings = Vec::new();
    for import in &surface.semantic_imports {
        bindings.extend(package_import_bindings_for_semantic_import(
            import,
            &root.root,
            &manifest,
            lock.as_ref(),
        ));
    }
    bindings
}

fn bindings_for_dependency(
    package_root: &Path,
    dependency_key: &str,
    dependency: &PackageDependency,
    lock: Option<&PackageLock>,
) -> Vec<InExternBinding> {
    let Some(install_path) =
        resolve_dependency_install_path(package_root, dependency_key, dependency, lock)
    else {
        return Vec::new();
    };
    bindings_for_install_path(&install_path, dependency_key, dependency)
}

fn bindings_for_install_path(
    install_path: &Path,
    dependency_key: &str,
    dependency: &PackageDependency,
) -> Vec<InExternBinding> {
    let metadata = match load_installed_metadata(install_path) {
        Some(metadata) => metadata,
        None => {
            let package_ref =
                crate::package_ref::package_ref_for_dependency(dependency_key, dependency);
            let language = package_ref
                .as_ref()
                .map(|package_ref| {
                    extern_language_for_ecosystem(&package_ref.ecosystem).to_string()
                })
                .unwrap_or_else(|| "package".to_string());
            let exports = package_ref
                .map(|package_ref| vec![crate::package_install::export_symbol_for(&package_ref)])
                .unwrap_or_default();
            return exports
                .into_iter()
                .map(|name| InExternBinding {
                    language: language.clone(),
                    params: vec![],
                    name,
                    required_capabilities: vec!["package.invoke".into()],
                    ret: None,
                })
                .collect();
        }
    };
    metadata
        .bindings
        .iter()
        .filter_map(|binding| {
            let mut params = Vec::with_capacity(binding.params.len());
            for (index, ty) in binding.params.iter().enumerate() {
                if !matches!(ty.as_str(), "string" | "String") {
                    return None;
                }
                params.push((format!("argument_{index}"), crate::core_ir::Typ::String));
            }
            // Only an adapter that runs a program needs a capability to invoke it.
            let required_capabilities = if binding.invoke.is_some() {
                vec!["package.invoke".to_string()]
            } else {
                Vec::new()
            };
            Some(InExternBinding {
                language: extern_language_for_ecosystem(&metadata.ecosystem).to_string(),
                name: binding.symbol.clone(),
                params,
                required_capabilities,
                ret: crate::package_runtime::binding_return_type(binding),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_ir::Typ;
    use crate::package_install::INSTALLED_PACKAGE_METADATA;
    use crate::package_manifest::{PACKAGE_MANIFEST_FILE, resolve_semantic_imports};

    #[test]
    fn maps_ecosystem_to_extern_language() {
        assert_eq!(extern_language_for_ecosystem("cargo"), "rust");
        assert_eq!(extern_language_for_ecosystem("npm"), "js");
        assert_eq!(extern_language_for_ecosystem("pypi"), "python");
        assert_eq!(extern_language_for_ecosystem("go"), "go");
        assert_eq!(extern_language_for_ecosystem("composer"), "php");
        assert_eq!(extern_language_for_ecosystem("nuget"), "dotnet");
        assert_eq!(extern_language_for_ecosystem("gem"), "ruby");
        assert_eq!(extern_language_for_ecosystem("hex"), "elixir");
        assert_eq!(extern_language_for_ecosystem("v"), "v");
        assert_eq!(extern_language_for_ecosystem("unknown"), "package");
        assert_eq!(extern_language_for_ecosystem(""), "package");
    }

    fn import_flask(metadata: &str) -> (Vec<String>, Vec<InExternBinding>) {
        let temp = std::env::temp_dir().join(format!(
            "package-extern-{}-{:?}-{}",
            std::process::id(),
            std::thread::current().id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let install_path = temp.join("vendor/pypi/flask");
        fs::create_dir_all(&install_path).expect("vendor dir");
        fs::write(install_path.join(INSTALLED_PACKAGE_METADATA), metadata).expect("metadata");
        fs::write(
            install_path.join("greet.py"),
            "def greet():\n    return 'flask'\n",
        )
        .expect("greet");
        fs::write(
            temp.join(PACKAGE_MANIFEST_FILE),
            "name: demo\nversion: 0.1.0\ndependencies:\n  pypi:flask:\n    version: path:vendor/pypi/flask\n    kind: pypi\n",
        )
        .expect("manifest");
        let manifest = crate::package_manifest::load_package_manifest(&temp).expect("manifest");
        let imports = resolve_semantic_imports(&["pip:flask".into()], Some(&manifest));
        let exports = export_symbols_for_resolved_import(&imports[0], &temp, &manifest, None);
        let bindings =
            package_import_bindings_for_semantic_import("pip:flask", &temp, &manifest, None);
        let _ = fs::remove_dir_all(temp);
        (exports, bindings)
    }

    #[test]
    fn synthesizes_bindings_from_installed_metadata() {
        let (_, bindings) = import_flask(
            r#"{"ecosystem":"pypi","name":"flask","version":"vendor","registry":"path","install_path":"vendor/pypi/flask","exports":["flask_greet","env-temp-dir","read-file"],"bindings":[{"symbol":"flask_greet","returns":"string","invoke":{"program":"python3","args":["-c","from greet import greet; import sys; sys.stdout.write(greet())"]}},{"symbol":"env-temp-dir","returns":"int","invoke":{"program":"python3","args":["-c","print(42)"]}},{"symbol":"read-file","returns":"bool","invoke":{"program":"python3","args":["-c","print(True)"]}}]}"#,
        );
        assert_eq!(bindings.len(), 3);
        assert_eq!(bindings[0].name, "flask_greet");
        assert_eq!(bindings[0].language, "python");
        for (binding, expected) in bindings.iter().zip([
            crate::core_ir::Typ::String,
            crate::core_ir::Typ::Int,
            crate::core_ir::Typ::Bool,
        ]) {
            let declaration = crate::in_lang_parse::surface::binding_decl(binding);
            assert!(
                matches!(declaration, crate::core_ir::Decl::Function { params, ret, .. }
                if params.is_empty() && ret == expected),
                "{binding:?}"
            );
        }
    }

    #[test]
    fn malformed_metadata_falls_back_to_dependency_binding() {
        let (exports, bindings) = import_flask(r#"{"exports":["stale"],"bindings":["#);
        assert!(exports.is_empty());
        assert_eq!(
            bindings,
            [InExternBinding {
                language: "python".into(),
                name: "pypi_flask".into(),
                params: vec![],
                required_capabilities: vec!["package.invoke".into()],
                ret: None,
            }]
        );
    }

    #[test]
    fn unsupported_params_skip_only_the_affected_binding() {
        let (exports, bindings) = import_flask(
            r#"{
                "ecosystem":"pypi", "name":"flask", "version":"vendor",
                "registry":"path", "install_path":"vendor/pypi/flask",
                "exports":["join", "repeat", "is_empty"],
                "bindings":[
                    {"symbol":"join", "params":["string", "String"], "returns":"string",
                     "invoke":{"program":"echo", "args":[]}},
                    {"symbol":"repeat", "params":["string", "int", "String"], "returns":"string"},
                    {"symbol":"is_empty", "params":["String"], "returns":"bool"}
                ]
            }"#,
        );
        assert_eq!(exports, ["join", "repeat", "is_empty"]);
        assert_eq!(
            bindings,
            [
                InExternBinding {
                    language: "python".into(),
                    name: "join".into(),
                    params: vec![
                        ("argument_0".into(), Typ::String),
                        ("argument_1".into(), Typ::String),
                    ],
                    required_capabilities: vec!["package.invoke".into()],
                    ret: Some(Typ::String),
                },
                InExternBinding {
                    language: "python".into(),
                    name: "is_empty".into(),
                    params: vec![("argument_0".into(), Typ::String)],
                    required_capabilities: vec![],
                    ret: Some(Typ::Bool),
                },
            ]
        );
    }
}
