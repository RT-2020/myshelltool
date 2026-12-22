use gpui_kit::{Context, Focusable, ScrollStrategy, Window};

use crate::files::{DirectoryListing, FileEntry};

use super::FilePanel;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoadedFileSide {
    Local,
    Remote,
}

#[derive(Clone)]
pub struct LoadedFileMatch {
    pub entry: FileEntry,
    pub side: LoadedFileSide,
    generation: u64,
    directory: String,
}

impl FilePanel {
    pub fn search_loaded_files(&self, query: &str, limit: usize) -> Vec<LoadedFileMatch> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        [
            (LoadedFileSide::Remote, self.directory_generation),
            (LoadedFileSide::Local, self.local.generation),
        ]
        .into_iter()
        .filter_map(|(side, generation)| Some((side, generation, self.search_listing(side)?.0)))
        .flat_map(|(side, generation, listing)| {
            let query = &query;
            listing
                .entries
                .iter()
                .filter(move |entry| {
                    entry.name.to_lowercase().contains(query)
                        || entry.path.to_lowercase().contains(query)
                })
                .map(move |entry| LoadedFileMatch {
                    entry: entry.clone(),
                    side,
                    generation,
                    directory: listing.path.clone(),
                })
        })
        .take(limit)
        .collect()
    }

    pub fn has_loaded_file(&self, result: &LoadedFileMatch) -> bool {
        self.locate_loaded_file(result).is_some()
    }

    pub fn reveal_loaded_file(
        &mut self,
        result: &LoadedFileMatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.locate_loaded_file(result) else {
            return false;
        };
        let (selected, scroll, input) = match result.side {
            LoadedFileSide::Remote => (
                &mut self.selected,
                &self.directory_scroll,
                &self.directory_input,
            ),
            LoadedFileSide::Local => {
                self.local.open = true;
                (
                    &mut self.local.selected,
                    &self.local.scroll,
                    &self.local.input,
                )
            }
        };
        selected.clear();
        selected.insert(result.entry.path.clone());
        scroll.scroll_to_item(index, ScrollStrategy::Center);
        input.focus_handle(cx).focus(window, cx);
        cx.notify();
        true
    }

    fn locate_loaded_file(&self, result: &LoadedFileMatch) -> Option<usize> {
        let (listing, generation) = self.search_listing(result.side)?;
        matching_entry_index(listing, generation, result)
    }

    fn search_listing(&self, side: LoadedFileSide) -> Option<(&DirectoryListing, u64)> {
        match side {
            LoadedFileSide::Remote
                if self.client.is_some()
                    && self.directory_task.is_none()
                    && self.directory_error.is_none() =>
            {
                Some((self.listing.as_ref()?, self.directory_generation))
            }
            LoadedFileSide::Local if self.local.request.is_none() && self.local.error.is_none() => {
                Some((self.local.listing.as_ref()?, self.local.generation))
            }
            _ => None,
        }
    }
}

fn matching_entry_index(
    listing: &DirectoryListing,
    generation: u64,
    result: &LoadedFileMatch,
) -> Option<usize> {
    if generation != result.generation || listing.path != result.directory {
        return None;
    }
    listing
        .entries
        .iter()
        .position(|entry| entry.path == result.entry.path && entry.kind == result.entry.kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::EntryKind;

    #[test]
    fn a_file_result_cannot_cross_a_directory_reload_path_or_kind_change() {
        let entry = FileEntry {
            name: "config".into(),
            path: "/demo/config".into(),
            kind: EntryKind::File,
            permissions: None,
            modified: None,
            size: 20,
            size_reported: true,
        };
        let mut listing = DirectoryListing {
            path: "/demo".into(),
            entries: vec![entry.clone()],
        };
        let hit = LoadedFileMatch {
            entry,
            side: LoadedFileSide::Remote,
            generation: 8,
            directory: listing.path.clone(),
        };
        assert_eq!(matching_entry_index(&listing, 8, &hit), Some(0));
        assert_eq!(matching_entry_index(&listing, 9, &hit), None);
        listing.entries[0].kind = EntryKind::Directory;
        assert_eq!(matching_entry_index(&listing, 8, &hit), None);
        listing.entries[0].kind = EntryKind::File;
        listing.path = "/other".into();
        assert_eq!(matching_entry_index(&listing, 8, &hit), None);
    }
}
