/* -------------------------------------------------------------------------- */
/*                                 closest.rs                                 */
/* -------------------------------------------------------------------------- */

//! What a name that matches nothing may have meant, to suggest in an error.
//! Only ever a suggestion: nothing is picked on the caller's behalf.

/// How alike two words must be to count as a misspelling of each other.
const ALIKE: f64 = 0.88;

/// The share of the query that must be found for a suggestion.
const ENOUGH: f64 = 0.34;

/// At most `limit` of `items`, each with the text it is known by, that share
/// the most words with `query`, best first and in their order on ties.
pub fn closest<T>(
    query: &str,
    items: impl IntoIterator<Item = (T, String)>,
    limit: usize,
) -> Vec<T> {
    let wanted = words(query);
    let mut scored: Vec<(f64, T)> = items
        .into_iter()
        .map(|(item, text)| (score(&wanted, &words(&text)), item))
        .filter(|(score, _)| *score >= ENOUGH)
        .collect();
    scored.sort_by(|(a, _), (b, _)| b.total_cmp(a));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, item)| item)
        .collect()
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The share of `wanted` found in `known`; longer words say more.
fn score(wanted: &[String], known: &[String]) -> f64 {
    let weight = |word: &String| word.chars().count() as f64;
    let total: f64 = wanted.iter().map(weight).sum();
    if total == 0.0 {
        return 0.0;
    }
    let found: f64 = wanted
        .iter()
        .map(|word| {
            let best = known
                .iter()
                .map(|other| likeness(word, other))
                .fold(0.0, f64::max);
            best * weight(word)
        })
        .sum();
    found / total
}

fn likeness(word: &str, other: &str) -> f64 {
    let long = word.chars().count() >= 4;
    if word == other || long && other.starts_with(word) {
        return 1.0;
    }
    let alike = strsim::jaro_winkler(word, other);
    // Numbers that differ a little, such as dates, are different.
    let digits = word.bytes().any(|byte| byte.is_ascii_digit());
    if long && !digits && alike >= ALIKE {
        alike
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of<'a>(query: &str, names: &[&'a str]) -> Vec<&'a str> {
        closest(query, names.iter().map(|name| (*name, (*name).into())), 3)
    }

    #[test]
    fn suggests_names_with_shared_or_misspelled_words_and_nothing_unrelated() {
        let names = ["project-sync", "deploy", "handoff", "sync-notes"];
        assert_eq!(of("project-sync Nash", &names)[0], "project-sync");
        assert_eq!(of("hey-deploy", &names), ["deploy"]);
        assert_eq!(of("handof", &names), ["handoff"]);
        assert!(of("merge", &names).is_empty());
        assert!(of("", &names).is_empty() && of("--", &names).is_empty());
    }

    #[test]
    fn the_start_of_an_id_finds_it_but_a_near_number_does_not() {
        let ids = ["20261214-154112345_ab", "20270101-090000000_cd"];
        assert_eq!(of("20261214-1541", &ids), [ids[0]]);
        assert!(of("20261215-1542", &ids).is_empty());
    }
}
