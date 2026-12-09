use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    #[default]
    Details,
    List,
    Icons,
    Tiles,
}

impl ViewMode {
    pub fn label(self) -> &'static str {
        match self {
            ViewMode::Details => "자세히",
            ViewMode::List => "목록",
            ViewMode::Icons => "아이콘",
            ViewMode::Tiles => "타일",
        }
    }

    pub fn all() -> [ViewMode; 4] {
        [
            ViewMode::Details,
            ViewMode::List,
            ViewMode::Icons,
            ViewMode::Tiles,
        ]
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnWidths {
    pub name: f32,
    pub status: f32,
    pub size: f32,
    pub modified: f32,
    pub kind: f32,
}

impl ColumnWidths {
    pub const DEFAULT_STATUS_WIDTH: f32 = 52.0;

    pub fn normalized(self) -> Self {
        let defaults = Self::default();
        let valid_width = |width: f32, fallback, min, max| {
            if width.is_finite() {
                width.clamp(min, max)
            } else {
                fallback
            }
        };
        Self {
            name: valid_width(self.name, defaults.name, 0.05, 0.95),
            status: valid_width(self.status, defaults.status, 24.0, 8192.0),
            size: valid_width(self.size, defaults.size, 0.05, 0.95),
            modified: valid_width(self.modified, defaults.modified, 0.05, 0.95),
            kind: valid_width(self.kind, defaults.kind, 0.05, 0.95),
        }
    }

    pub fn name_right(&self, width: f32) -> f32 {
        width * self.name
    }

    pub fn size_right(&self, width: f32) -> f32 {
        width * (self.name + self.size)
    }

    pub fn modified_right(&self, width: f32) -> f32 {
        width * (self.name + self.size + self.modified)
    }

    pub fn kind_left(&self, width: f32) -> f32 {
        self.modified_right(width)
    }
}

impl Default for ColumnWidths {
    fn default() -> Self {
        Self {
            name: 0.50,
            status: Self::DEFAULT_STATUS_WIDTH,
            size: 0.16,
            modified: 0.23,
            kind: 0.11,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_column_widths_keep_independent_values_and_default_missing_status() {
        let columns: ColumnWidths =
            serde_json::from_str(r#"{"name":0.5,"size":0.2,"modified":0.35,"kind":0.25}"#).unwrap();
        let columns = columns.normalized();
        assert_eq!(columns.status, ColumnWidths::DEFAULT_STATUS_WIDTH);
        assert_eq!(columns.name, 0.5);
        assert_eq!(columns.modified, 0.35);
        assert_eq!(columns.kind, 0.25);
    }
}
