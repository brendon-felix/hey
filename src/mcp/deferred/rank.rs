//! Shared lexical ranking for built-in and deferred tool metadata.

pub(crate) struct Candidate<'a> {
    pub server: &'a str,
    pub name: &'a str,
    pub description: &'a str,
}

/// Matching candidate indices in descending relevance, preserving input order on ties.
/// A blank query matches every candidate in input order.
pub(crate) fn ranked(query: &str, candidates: &[Candidate<'_>]) -> Vec<usize> {
    let query = query.trim();
    if query.is_empty() || candidates.is_empty() {
        return (0..candidates.len()).collect();
    }

    let query_tokens = tokens(query);
    let mut terms: Vec<&str> = query_tokens
        .iter()
        .map(String::as_str)
        .filter(|term| !is_filler(term))
        .collect();
    terms.sort_unstable();
    terms.dedup();

    let docs: Vec<_> = candidates
        .iter()
        .map(|candidate| {
            [
                tokens(candidate.name),
                tokens(candidate.server),
                tokens(candidate.description),
            ]
        })
        .collect();
    let population = docs.len() as f64;
    let averages: [f64; 3] = std::array::from_fn(|field| {
        (docs.iter().map(|doc| doc[field].len()).sum::<usize>() as f64 / population).max(1.0)
    });
    let lower_query = query.to_lowercase();
    let mut scores: Vec<_> = candidates
        .iter()
        .zip(&docs)
        .map(|(candidate, doc)| {
            let name = candidate.name.to_lowercase();
            let exact = if qualified_exact(&lower_query, &candidate.server.to_lowercase(), &name) {
                3
            } else if lower_query == name {
                2
            } else if !query_tokens.is_empty() && query_tokens == doc[0] {
                1
            } else {
                0
            };
            (exact, 0.0)
        })
        .collect();

    // BM25F: normalize each field's term frequency by its length, combine with
    // field weights, then saturate and scale by corpus-wide inverse document frequency.
    const WEIGHTS: [f64; 3] = [4.0, 1.5, 1.0]; // tool name, server, description
    const LENGTH_PENALTY: [f64; 3] = [0.25, 0.25, 0.65];
    const K1: f64 = 1.2;
    let mut frequencies = vec![0.0; docs.len()];
    for term in terms {
        let mut hits = 0;
        for ((doc, candidate), frequency) in docs.iter().zip(candidates).zip(&mut frequencies) {
            *frequency = (0..3)
                .map(|field| {
                    let count = doc[field]
                        .iter()
                        .filter(|word| word.as_str() == term)
                        .count();
                    let length = doc[field].len() as f64 / averages[field];
                    WEIGHTS[field] * count as f64
                        / (1.0 - LENGTH_PENALTY[field] + LENGTH_PENALTY[field] * length)
                })
                .sum();
            if candidate.server == "builtin" && alias_matches(candidate.name, term, &query_tokens) {
                *frequency += 3.0;
            }
            hits += usize::from(*frequency > 0.0);
        }
        let hits = hits as f64;
        let idf = ((population - hits + 0.5) / (hits + 0.5)).ln_1p();
        for ((_, score), &frequency) in scores.iter_mut().zip(&frequencies) {
            *score += idf * (K1 + 1.0) * frequency / (K1 + frequency);
        }
    }

    let mut indices: Vec<_> = (0..candidates.len())
        .filter(|&i| scores[i].0 > 0 || scores[i].1 > 0.0)
        .collect();
    indices.sort_by(|&a, &b| {
        scores[b]
            .0
            .cmp(&scores[a].0)
            .then_with(|| scores[b].1.total_cmp(&scores[a].1))
    });
    indices
}

fn qualified_exact(query: &str, server: &str, name: &str) -> bool {
    if server.is_empty() {
        return false;
    }
    let matches = |query: &str, separator: &str| {
        query
            .strip_prefix(server)
            .and_then(|suffix| suffix.strip_prefix(separator))
            == Some(name)
    };
    [":", "/", ".", "__"]
        .into_iter()
        .any(|separator| matches(query, separator))
        || query
            .strip_prefix("mcp:")
            .is_some_and(|query| matches(query, ":"))
        || query
            .strip_prefix("mcp__")
            .is_some_and(|query| matches(query, "__"))
}

fn tokens(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut previous = None::<char>;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if !ch.is_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            previous = None;
            continue;
        }
        // Split camelCase and the last capital in an acronym (e.g. HTTPServer).
        if ch.is_uppercase()
            && previous.is_some_and(|prev| {
                prev.is_lowercase()
                    || (prev.is_uppercase() && chars.peek().is_some_and(|next| next.is_lowercase()))
            })
        {
            words.push(std::mem::take(&mut word));
        }
        word.extend(ch.to_lowercase());
        previous = Some(ch);
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

fn is_filler(term: &str) -> bool {
    matches!(
        term,
        "a" | "an"
            | "and"
            | "are"
            | "can"
            | "for"
            | "i"
            | "in"
            | "is"
            | "me"
            | "of"
            | "on"
            | "or"
            | "please"
            | "the"
            | "to"
            | "with"
            | "you"
    )
}

fn alias_matches(name: &str, term: &str, query: &[String]) -> bool {
    match (name, term) {
        ("process_list", "job" | "jobs") | ("move", "rename" | "renaming") | ("table", "grid") => {
            true
        }
        ("process_list", "background" | "command" | "commands") => query.windows(2).any(|pair| {
            pair[0] == "background" && matches!(pair[1].as_str(), "command" | "commands")
        }),
        ("table", "render") => query.iter().any(|word| word == "grid"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool<'a>(server: &'a str, name: &'a str, description: &'a str) -> Candidate<'a> {
        Candidate {
            server,
            name,
            description,
        }
    }

    #[test]
    fn exact_names_outrank_lexical_matches() {
        let tools = [
            tool("other", "process-list", "List processes and process lists."),
            tool("other", "process_list_all", "List every process."),
            tool("builtin", "process_list", ""),
        ];
        assert_eq!(ranked("PROCESS_LIST", &tools), [2, 0, 1]);
    }

    #[test]
    fn qualified_names_disambiguate_identical_tool_names() {
        let tools = [
            tool("other", "read_file", "Read a file."),
            tool("files", "metadata", "Metadata about files."),
            tool("files", "read_file", ""),
        ];
        for query in [
            "FILES:read_file",
            "files/read_file",
            "mcp:files:read_file",
            "mcp__files__read_file",
        ] {
            assert_eq!(ranked(query, &tools)[0], 2, "{query}");
        }
    }

    #[test]
    fn paraphrases_use_builtin_aliases() {
        let tools = [
            tool("other", "process_list", ""),
            tool("other", "move", ""),
            tool("other", "table", ""),
            tool("builtin", "process_kill", "Stop a background process."),
            tool("builtin", "move", "Move a file."),
            tool("builtin", "table", "Show a table."),
            tool("builtin", "process_list", "List the background processes."),
        ];
        assert_eq!(ranked("jobs", &tools), [6]);
        assert_eq!(ranked("background commands", &tools), [6, 3]);
        assert_eq!(ranked("rename", &tools), [4]);
        assert_eq!(ranked("render a grid", &tools), [5]);
    }

    #[test]
    fn splits_names_and_favors_name_hits_over_description_hits() {
        let tools = [
            tool("one", "open", "Open an HTTP link."),
            tool("two", "openHTTPLink", ""),
        ];
        assert_eq!(ranked("http link", &tools), [1, 0]);
        assert_eq!(ranked("open http link", &tools), [1, 0]);
    }

    #[test]
    fn blank_queries_and_ties_keep_input_order() {
        let tools = [tool("b", "open", ""), tool("a", "open", "")];
        assert_eq!(ranked(" \n", &tools), [0, 1]);
        assert_eq!(ranked("open", &tools), [0, 1]);
    }

    #[test]
    fn unrelated_queries_do_not_match_substrings_or_filler() {
        let tools = [tool("files", "read_file", "Read the contents of a file.")];
        assert!(ranked("can you readjust the profiles?", &tools).is_empty());
        assert!(ranked("calendar appointments", &tools).is_empty());
    }
}
