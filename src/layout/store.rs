use super::model::LayoutProfile;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const STORE_SCHEMA_VERSION: u32 = 1;
const STORE_FILE_NAME: &str = "display-layouts.json";

/// Versioned collection of all saved layout profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutProfileStore {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub armed_profile_id: Option<String>,
    #[serde(default)]
    pub profiles: Vec<LayoutProfile>,
}

impl Default for LayoutProfileStore {
    fn default() -> Self {
        Self {
            schema_version: STORE_SCHEMA_VERSION,
            armed_profile_id: None,
            profiles: Vec::new(),
        }
    }
}

impl LayoutProfileStore {
    /// Loads a store, preserving malformed JSON for diagnosis and returning an empty store.
    pub fn load_from(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };

        match serde_json::from_str::<Self>(&contents) {
            Ok(store) if store.schema_version == STORE_SCHEMA_VERSION => Ok(store),
            Ok(store) => Err(unsupported_schema_error(store.schema_version)),
            Err(_) => {
                preserve_corrupt_store(path)?;
                Ok(Self::default())
            }
        }
    }

    /// Writes the store through a sibling temporary file before replacing the destination.
    pub fn save_to(&self, path: impl AsRef<Path>) -> io::Result<()> {
        if self.schema_version != STORE_SCHEMA_VERSION {
            return Err(unsupported_schema_error(self.schema_version));
        }

        let path = path.as_ref();
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "layout store path has no parent",
            )
        })?;
        fs::create_dir_all(parent)?;

        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        let temporary_path = sibling_temporary_path(path);
        fs::write(&temporary_path, json)?;

        match fs::rename(&temporary_path, path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&temporary_path);
                Err(error)
            }
        }
    }

    pub fn default_user_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|appdata| appdata.join("Polterdesk").join(STORE_FILE_NAME))
    }

    pub fn default_user_path_or_error() -> io::Result<PathBuf> {
        Self::default_user_path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not set"))
    }

    pub fn load_default_user_store() -> io::Result<Self> {
        Self::load_from(Self::default_user_path_or_error()?)
    }

    pub fn save_default_user_store(&self) -> io::Result<()> {
        self.save_to(Self::default_user_path_or_error()?)
    }
}

fn default_schema_version() -> u32 {
    STORE_SCHEMA_VERSION
}

fn unsupported_schema_error(schema_version: u32) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unsupported layout store schema version {schema_version}"),
    )
}

fn preserve_corrupt_store(path: &Path) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "layout store path has no parent",
        )
    })?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    let corrupt_path = parent.join(format!("display-layouts.corrupt-{timestamp}.json"));
    fs::rename(path, corrupt_path)
}

fn sibling_temporary_path(path: &Path) -> PathBuf {
    let parent = path.parent().expect("checked by save_to");
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("display-layouts.json");
    parent.join(format!(".{file_name}.{timestamp}.tmp"))
}
