use std::path::Path;

use mxconfig::host::Roots;

/// Every root under `base`, as mxconfig's own tests lay them out.
pub fn under(base: &Path) -> Roots {
    Roots {
        schema_dirs: vec![base.join("schemas")],
        vendor_dir: Some(base.join("vendor")),
        admin_dir: Some(base.join("admin")),
        user_dir: Some(base.join("user")),
        lock_dir: Some(base.join("run")),
        manifest_dir: Some(base.join("manifests")),
        serving: None,
    }
}
