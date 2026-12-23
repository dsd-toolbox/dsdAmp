//! Names for queue entries, and finding them: what "jump to file" searches in every front end.

use std::path::Path;

use crate::State;

/// How queue entry `index` is shown: `Artist - Title` when its metadata is known, else the
/// file name without its extension. `None` past the end of the queue.
pub fn label(state: &State, index: usize) -> Option<String> {
    let path = state.queue.get(index)?;
    if let Some(meta) = state.queue_meta.get(path) {
        return Some(titled(&meta.title, meta.artist.as_deref()));
    }
    Some(stem(path))
}

/// `Artist - Title`, or the title alone when there is no artist.
pub(crate) fn titled(title: &str, artist: Option<&str>) -> String {
    match artist {
        Some(a) if !a.is_empty() => format!("{a} - {title}"),
        _ => title.to_owned(),
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().map_or_else(|| path.display().to_string(), |s| s.to_string_lossy().into_owned())
}

/// The queue entries that match `query`, in queue order.
///
/// The query is split at spaces. An entry matches when each word is somewhere in its
/// [`label`] or its file name, in any order. Upper and lower case are the same. An empty
/// query matches every entry.
pub fn find(state: &State, query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    (0..state.queue.len())
        .filter(|&i| {
            words.is_empty() || {
                let text = haystack(state, i);
                words.iter().all(|w| text.contains(w))
            }
        })
        .collect()
}

/// The lower-case text a query is looked for in. A line break keeps a word from matching
/// across the label and the file name.
fn haystack(state: &State, index: usize) -> String {
    let label = label(state, index).unwrap_or_default();
    let file = state.queue.get(index).and_then(|p| p.file_name()).unwrap_or_default();
    format!("{label}\n{}", file.to_string_lossy()).to_lowercase()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{find, label};
    use crate::{QueueMeta, State};

    fn queue() -> State {
        let mut state = State::default();
        state.queue = vec![
            "/music/01 - Blue Train.dsf".into(),
            "/music/02 - Moment's Notice.flac".into(),
            "/music/disc.iso/3".into(),
            "/music/ÉTUDE.wav".into(),
        ];
        let meta = QueueMeta::new("Lazy Bird", Some("John Coltrane".into()), Duration::from_secs(60));
        state.queue_meta.insert("/music/disc.iso/3".into(), meta);
        state
    }

    #[test]
    fn labels_come_from_metadata_and_then_the_file_name() {
        let state = queue();
        assert_eq!(label(&state, 0).as_deref(), Some("01 - Blue Train"));
        assert_eq!(label(&state, 2).as_deref(), Some("John Coltrane - Lazy Bird"));
        assert_eq!(label(&state, 4), None);
    }

    #[test]
    fn every_word_must_match_in_any_order_and_case() {
        let state = queue();
        assert_eq!(find(&state, "train BLUE"), [0]);
        assert_eq!(find(&state, "coltrane bird"), [2]);
        assert_eq!(find(&state, "étude"), [3]);
        assert_eq!(find(&state, "blue bird"), [0usize; 0]);
    }

    #[test]
    fn the_file_name_counts_and_the_folder_does_not() {
        let state = queue();
        assert_eq!(find(&state, "flac"), [1]);
        assert_eq!(find(&state, "music"), [0usize; 0]);
    }

    #[test]
    fn an_empty_query_lists_everything() {
        assert_eq!(find(&queue(), "  "), [0, 1, 2, 3]);
        assert_eq!(find(&State::default(), "a"), [0usize; 0]);
    }
}
