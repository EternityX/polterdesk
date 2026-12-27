//! Icons compiled into the executable and served to GPUI by path.

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

pub const PENCIL: &str = "icons/pencil.svg";

const ICONS: [(&str, &[u8]); 1] = [(PENCIL, include_bytes!("../../assets/icons/pencil.svg"))];

pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, data)| Cow::Borrowed(*data)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}
