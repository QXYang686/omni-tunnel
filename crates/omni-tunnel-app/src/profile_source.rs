use std::path::Path;

use anyhow::Result;
use omni_tunnel_core::commands::profile;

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
