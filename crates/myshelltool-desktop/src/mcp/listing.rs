//! Summarize the visible, already-loaded GUI directory without fetching anything.

use serde_json::{Value, json};

use crate::files::{DirectoryListing, EntryKind};

pub(crate) const MAX_ENTRIES: usize = 128;

pub(crate) fn snapshot(listing: &DirectoryListing) -> Value {
    let mut entries = Vec::new();
    let source_truncated = listing.entries.len() > super::FILE_SEARCH_CACHE_LIMIT;
    let mut truncated = source_truncated;
    let mut filtered = false;
    for item in listing.entries.iter().take(super::FILE_SEARCH_CACHE_LIMIT) {
        if !matches!(item.kind, EntryKind::File | EntryKind::Directory)
            || item.name.chars().count() > 256
            || item.name.chars().any(super::unsafe_display_char)
            || myshelltool_core::redact_output(&item.name) != item.name
            || !super::shareable_path(&item.path)
        {
            filtered = true;
            continue;
        }
        if entries.len() == MAX_ENTRIES {
            truncated = true;
            continue;
        }
        entries.push(json!({
            "name":item.name, "path":item.path, "size":item.size,
            "kind":if item.kind == EntryKind::Directory { "directory" } else { "file" },
            "modified":"", "permissions":null
        }));
    }
    json!({"entries":entries,"snapshot":{"limit":MAX_ENTRIES,"truncated":truncated,
        "sourceTruncated":source_truncated,"someEntriesOmitted":filtered || truncated,"recursive":false}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::FileEntry;

    #[test]
    fn eligible_items_fill_the_limit_and_omissions_are_reported() {
        let item = |name: String| FileEntry {
            path: format!("/demo/{name}"),
            name,
            kind: EntryKind::File,
            size: 2,
            size_reported: true,
            modified: None,
            permissions: None,
        };
        let mut entries = (0..MAX_ENTRIES)
            .map(|i| item(format!(".hidden-{i}")))
            .collect::<Vec<_>>();
        entries.extend((0..MAX_ENTRIES + 2).map(|i| item(format!("visible-{i}"))));
        let mut listing = DirectoryListing {
            path: "/demo".into(),
            entries,
        };
        let page = snapshot(&listing);
        assert_eq!(page["entries"].as_array().unwrap().len(), MAX_ENTRIES);
        assert_eq!(page["entries"][0]["name"], "visible-0");
        assert!(!page.to_string().contains(".hidden-"));
        assert_eq!(page["snapshot"]["truncated"], true);
        assert_eq!(page["snapshot"]["sourceTruncated"], false);
        listing.entries = vec![item("one.txt".into())];
        assert_eq!(snapshot(&listing)["snapshot"]["someEntriesOmitted"], false);
    }
}
