use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use omni_tunnel_core::commands::profile;
use omni_tunnel_core::commands::profile::{ProfileDocument, ProfileSourceKind};

use crate::state::ProfileEntry;

/// Resolves a profile source into the profiles it exposes.
///
/// The source may be a single profile file, a manifest, or a directory of
/// direct `*.toml` files; see [`omni_tunnel_core::commands::profile::load_set`].
pub fn load_profile_source(source: &Path) -> Result<Vec<ProfileEntry>> {
    let references = profile::load_set(source)?;
    Ok(references
        .into_iter()
        .map(|reference| ProfileEntry {
            name: reference.name,
            path: reference.path,
        })
        .collect())
}

pub fn load_profile_document(path: &Path) -> Result<ProfileDocument> {
    profile::load_document(path)
}

pub fn save_profile_document(path: &Path, document: &ProfileDocument) -> Result<()> {
    profile::save_document(path, document)
}

pub fn profile_source_kind(source: &Path) -> Result<ProfileSourceKind> {
    profile::source_kind(source)
}

/// Creates a new profile file in `source` and, for manifests, registers it.
///
/// The display name is also used to derive a new file name. Existing files are
/// never overwritten; a numeric suffix is added until the name is free.
pub fn create_profile(source: &Path, name: &str, document: &ProfileDocument) -> Result<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        bail!("profile name must not be empty");
    }
    let (source, kind) = profile::resolve_source(source)?;
    let base_dir = match kind {
        ProfileSourceKind::Directory => source.clone(),
        ProfileSourceKind::Manifest => source
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
        ProfileSourceKind::SingleFile => {
            bail!(
                "cannot create a new profile while the source is a single profile file; choose a directory or a manifest"
            );
        }
    };

    let stem = profile_file_stem(name);
    let mut path = base_dir.join(format!("{stem}.toml"));
    let mut suffix = 2u32;
    while path.exists() {
        path = base_dir.join(format!("{stem}-{suffix}.toml"));
        suffix += 1;
    }
    profile::save_document(&path, document)?;

    if kind == ProfileSourceKind::Manifest
        && let Err(err) = profile::append_manifest_profile(&source, Some(name), &path)
    {
        let _ = std::fs::remove_file(&path);
        return Err(err);
    }
    Ok(path)
}

fn profile_file_stem(name: &str) -> String {
    let mut stem = String::new();
    for character in name.chars() {
        if character.is_alphanumeric() || matches!(character, '-' | '_' | '.') {
            stem.push(character);
        } else {
            stem.push('-');
        }
    }
    let stem = stem.trim_matches(['-', '.']).to_owned();
    if stem.is_empty() {
        "profile".to_owned()
    } else {
        stem
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_tunnel_core::commands::profile::{ConnectionDocument, TaskDocument};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "omni-tunnel-app-profile-{}-{label}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp directory");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn document() -> ProfileDocument {
        ProfileDocument {
            connection: Some(ConnectionDocument {
                host: Some("example.com".to_owned()),
                user: Some("alice".to_owned()),
                port: None,
                identity_file: Vec::new(),
                password: None,
                jump: None,
                agent: None,
            }),
            tasks: vec![TaskDocument::Watchdog {
                interval: 5,
                count: 3,
            }],
        }
    }

    #[test]
    fn create_profile_in_directory_uses_sanitized_unique_name() {
        let temp = TempDir::new("directory");
        let existing = temp.path.join("My-Profile.toml");
        std::fs::write(&existing, "x = 1\n").expect("write existing profile");

        let created = create_profile(&temp.path, "My Profile", &document())
            .expect("profile should be created");

        assert_eq!(created, temp.path.join("My-Profile-2.toml"));
        assert!(created.exists());
        let entries = load_profile_source(&temp.path).expect("directory should load");
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|entry| entry.path == created));
    }

    #[test]
    fn create_profile_in_manifest_adds_reference() {
        let temp = TempDir::new("manifest");
        std::fs::write(temp.path.join("alpha.toml"), "x = 1\n").expect("write alpha");
        let manifest = temp.path.join("manifest.toml");
        std::fs::write(&manifest, "# header\n[[profiles]]\npath = \"alpha.toml\"\n")
            .expect("write manifest");

        let created = create_profile(&manifest, "Beta", &document())
            .expect("manifest profile should be created");

        assert_eq!(created, temp.path.join("Beta.toml"));
        let entries = load_profile_source(&manifest).expect("manifest should load");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].name, "Beta");
        assert_eq!(entries[1].path, created);
        let contents = std::fs::read_to_string(&manifest).expect("read manifest");
        assert!(contents.starts_with("# header\n"), "{contents}");
    }

    #[test]
    fn create_profile_rejects_single_file_source() {
        let temp = TempDir::new("single");
        let profile = temp.path.join("one.toml");
        std::fs::write(&profile, "x = 1\n").expect("write profile");

        let error = create_profile(&profile, "Two", &document())
            .expect_err("single file source should reject new profiles");

        assert!(
            format!("{error:#}").contains("single profile file"),
            "{error:#}"
        );
    }

    #[test]
    fn load_and_save_profile_document_round_trip() {
        let temp = TempDir::new("save");
        let path = temp.path.join("saved.toml");

        save_profile_document(&path, &document()).expect("profile should save");
        let loaded = load_profile_document(&path).expect("profile document should load");

        assert_eq!(loaded, document());
    }
}
