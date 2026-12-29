use crate::{ContentHit, FileHit};
use std::cmp::Ordering;
use std::path::Path;
use winfinder_core::OneDriveStatus;

#[derive(Clone, Copy, Debug, Default)]
pub struct HitMetadata {
    pub modified: Option<i64>,
    pub created: Option<i64>,
    pub status: Option<OneDriveStatus>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultColumn {
    Name,
    Status,
    Modified,
    Type,
    Folder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResultOrder {
    pub column: ResultColumn,
    pub descending: bool,
}

pub fn result_type(path: &Path, is_dir: bool) -> &str {
    if is_dir {
        "Folder"
    } else {
        path.extension()
            .and_then(|extension| extension.to_str())
            .filter(|extension| !extension.is_empty())
            .unwrap_or("File")
    }
}

impl ResultOrder {
    pub(crate) fn files(self, hits: &mut [FileHit]) {
        hits.sort_by_cached_key(|hit| {
            let name = hit.path.file_name().unwrap_or(hit.path.as_os_str());
            (
                self.key(&hit.path, &name.to_string_lossy(), hit.is_dir, hit.metadata),
                hit.path.clone(),
            )
        });
    }

    pub(crate) fn content(self, hits: &mut [ContentHit]) {
        hits.sort_by_cached_key(|hit| {
            (
                self.key(&hit.location.path, &hit.title, false, hit.metadata),
                hit.location.path.clone(),
                hit.location.node,
                hit.location.attachment,
            )
        });
    }

    fn key(self, path: &Path, name: &str, is_dir: bool, metadata: HitMetadata) -> Key {
        let value = match self.column {
            ResultColumn::Name => Value::Text(name.to_owned()),
            ResultColumn::Status => Value::Status(match metadata.status {
                None => 0,
                Some(OneDriveStatus::AlwaysAvailable) => 1,
                Some(OneDriveStatus::LocallyAvailable) => 2,
                Some(OneDriveStatus::NotInSync) => 3,
                Some(OneDriveStatus::OnlineOnly) => 4,
            }),
            ResultColumn::Modified => Value::Date(metadata.modified),
            ResultColumn::Type => Value::Text(result_type(path, is_dir).to_owned()),
            ResultColumn::Folder => {
                Value::Text(path.parent().unwrap_or(path).to_string_lossy().into_owned())
            }
        };
        Key {
            value,
            descending: self.descending,
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Value {
    Text(String),
    Date(Option<i64>),
    Status(u8),
}

#[derive(Eq)]
struct Key {
    value: Value,
    descending: bool,
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.descending.cmp(&other.descending).then_with(|| {
            let order = match (&self.value, &other.value) {
                (Value::Text(left), Value::Text(right)) => {
                    winfinder_core::entry::natural_cmp(left, right)
                }
                (left, right) => left.cmp(right),
            };
            if self.descending {
                order.reverse()
            } else {
                order
            }
        })
    }
}
