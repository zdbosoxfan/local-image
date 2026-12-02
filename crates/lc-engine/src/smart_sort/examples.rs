//! Pure logic for creating a Smart Sort category from example photos. Prototypes live in
//! the same L2-normalised embedding space as the store.

use super::store::normalized;

/// Mean of the exemplar embeddings, L2-normalised; None if empty or dimensions differ or the mean is ~zero.
pub fn exemplar_prototype(embeddings: &[&[f32]]) -> Option<Vec<f32>> {
    if embeddings.is_empty() {
        return None;
    }
    let dim = embeddings[0].len();
    if dim == 0 {
        return None;
    }
    let mut sum = vec![0.0; dim];
    for e in embeddings {
        if e.len() != dim {
            return None;
        }
        for (s, v) in sum.iter_mut().zip(e.iter()) {
            *s += *v;
        }
    }
    normalized(sum, dim).ok()
}

/// Suggest a folder name from the most common existing keyword among the exemplars' keywords
/// (case-insensitive, ties → alphabetical), else "New Folder".
pub fn suggest_name(keywords_per_photo: &[Vec<String>]) -> String {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for photo in keywords_per_photo {
        let keywords: std::collections::BTreeSet<_> = photo
            .iter()
            .map(|keyword| keyword.rsplit('|').next().unwrap_or_default().trim().to_lowercase())
            .filter(|keyword| !keyword.is_empty() && keyword != "unsorted")
            .collect();
        for keyword in keywords {
            *counts.entry(keyword).or_insert(0) += 1;
        }
    }
    let max = counts.values().copied().max().unwrap_or(0);
    counts
        .into_iter()
        .filter(|(_, count)| *count == max)
        .min_by(|a, b| a.0.cmp(&b.0))
        .map(|(keyword, _)| keyword)
        .unwrap_or_else(|| "New Folder".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: &[f32], expected: &[f32]) {
        assert_eq!(actual.len(), expected.len());
        for (a, e) in actual.iter().zip(expected) {
            assert!((a - e).abs() < 1e-6, "expected {expected:?}, got {actual:?}");
        }
    }

    #[test]
    fn exemplar_prototype_averages_direction() {
        let e1 = [1.0, 0.0, 0.0];
        let e2 = [1.0, 0.0, 0.0];
        let e3 = [0.6, 0.8, 0.0];
        let proto = exemplar_prototype(&[&e1, &e2, &e3]).unwrap();
        let expected = normalized(vec![2.6, 0.8, 0.0], 3).unwrap();
        assert_close(&proto, &expected);
    }

    #[test]
    fn exemplar_prototype_rejects_empty_mismatched_zero() {
        assert!(exemplar_prototype(&[]).is_none());
        assert!(exemplar_prototype(&[&[1.0, 0.0], &[0.0, 1.0, 0.0]]).is_none());
        assert!(exemplar_prototype(&[&[0.0, 0.0]]).is_none());
    }

    #[test]
    fn suggest_name_hierarchical_keywords_are_valid_category_names() {
        let keywords = vec![vec!["Topics|Speakers".into(), "speakers".into(), "Topics|Unsorted".into()], vec!["Topics|Speakers".into(), "".into()]];
        assert_eq!(suggest_name(&keywords), "speakers");
        assert_eq!(suggest_name(&[vec!["Unsorted".into(), "".into()]]), "New Folder");
    }

    #[test]
    fn suggest_name_counts_case_insensitive_and_ties_alphabetical() {
        let keywords = vec![vec!["Cat".to_string(), "dog".to_string()], vec!["cat".to_string(), "bird".to_string()]];
        assert_eq!(suggest_name(&keywords), "cat");

        let tied = vec![vec!["zebra".to_string()], vec!["apple".to_string()], vec!["zebra".to_string()], vec!["apple".to_string()]];
        assert_eq!(suggest_name(&tied), "apple");

        assert_eq!(suggest_name(&[]), "New Folder");
    }
}
