use super::model::LayoutProfile;
use crate::files;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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
        let contents = match fs::read(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };

        match serde_json::from_slice::<Self>(&contents) {
            Ok(store) if store.schema_version == STORE_SCHEMA_VERSION => Ok(store),
            Ok(store) => Err(unsupported_schema_error(store.schema_version)),
            Err(_) => {
                files::set_aside_corrupt(path)?;
                Ok(Self::default())
            }
        }
    }

    /// Writes the store through a sibling temporary file before replacing the destination.
    pub fn save_to(&self, path: impl AsRef<Path>) -> io::Result<()> {
        if self.schema_version != STORE_SCHEMA_VERSION {
            return Err(unsupported_schema_error(self.schema_version));
        }

        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        files::write_atomically(path.as_ref(), &json)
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
