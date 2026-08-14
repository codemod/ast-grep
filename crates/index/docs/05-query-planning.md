# Query planning

## 1. Planner contract

The planner reads a compiled ast-grep rule and creates a conservative candidate
expression. It keeps the unchanged `RuleCore` as the exact verifier.

Candidate domains are separate:

- file candidates;
- document candidates;
- node candidates.

The expression supports intersection, union, and conservative widening. It can
use required text, syntax kinds, ranges, relation expansions, and safe exact
exclusion.

If the planner cannot prove that a predicate is required, it must use `All` or
`Unknown`. It must not guess.

## 2. Rule inspection

The config crate exposes a read-only normalized rule inspection. It describes:

- `kind`;
- `pattern`;
- `regex`;
- `all`, `any`, and `not`;
- `inside`, `has`, `precedes`, and `follows`;
- `nthChild`;
- fields and `stopBy`;
- constraints and utility rule provenance.

Global utility rules keep provenance. This prevents a planner from treating a
metavariable that uses a private match environment as a safe cross-rule text
join.

Captures from `any` alternatives and stop rules are not treated as unconditional
capture context. This avoids false negatives and incorrect capture labels.

## 3. Kind rules

Example:

```yaml
rule:
  kind: identifier
```

**Current fast path:** map the language-local runtime kind ID to a sorted node
posting. This avoids visiting nodes of other kinds.

Finding the posting header can be constant time with a direct array or hash
table. The current encoded route uses sorted keys and binary search. Returning
results still costs time proportional to the nodes that the caller consumes.

Therefore kind search is not `O(1)` end to end. The lookup can be `O(1)`, but a
page of `M` results costs at least `O(M)`.

## 4. Regex rules

Example:

```yaml
rule:
  regex: 'TODO.*FIXME'
```

The preferred path follows the same core idea as Zoekt:

1. parse the regex syntax;
2. extract literals that every match must contain;
3. split a literal into trigrams;
4. intersect trigram postings to find candidate files or shards;
5. run the real regex only on those candidates.

For `TODO.*FIXME`, `TODO` and `FIXME` are both required. The router can use the
rarest safe literal first.

For `TODO|FIXME`, neither word is required in every match. The planner uses a
union or a broader fallback.

For a regex such as `.*`, there is no safe required literal. Exact work can be
proportional to the complete scope.

**Current:** the crate uses `regex-syntax` for safe literal analysis and has
byte, pair, and trigram file postings. Exact regex still runs on candidate node
text or source ranges.

A rule such as this is a file-wide text query:

```yaml
rule:
  kind: program
  regex: foo
```

The `program` node covers the complete file. The text router finds files that
contain `foo`. Exact verification checks the root range in those files.

## 5. Pattern rules

Example from the corpus:

```yaml
rule:
  pattern: 'console.log("[hello]", $$$ARGS)'
```

The planner can derive:

- a root syntax kind such as a call expression;
- exact named terminals such as `console`, `log`, and `[hello]`;
- the rare required text `[hello]`;
- a root-to-leaf kind path for each named terminal.

A useful candidate path is:

```text
shards with "[hello]"
  intersect shards with the root kind
  intersect an optional terminal-path Bloom filter
  -> exact leaf nodes for every named terminal
  -> walk each required kind path to the same root candidate
  -> intersect the root candidates for all terminals
  -> exact pattern verification
```

The exact verifier checks:

- grammar-specific pattern shape;
- named and anonymous terminals;
- metavariable boundaries;
- variadic capture `$$$ARGS`;
- capture values and equality;
- exact ast-grep matching rules.

The index can one-shot a pattern only when the projection contains a complete
proof for all of those semantics. The current engine has exact projection
proofs for some shapes and falls back to `RuleCore` for the rest. Preserving
parity is more important than removing every verifier call.

Before the path join, this exact selective pattern had zero matches in the
14-repository corpus but still verified 21,742 candidates and read about 242
MB. With projection schema 9, the same parity-checked query routes to zero
shards, verifies zero candidates, touches zero projection/CST bytes, and has a
0.32 ms warm p50 in the 2026-08-14 five-sample run. Lazy route loading raised
that run's warm p95 to 191.46 ms; the exhaustive indexed query took 0.22 ms.

The route Bloom filter is only a conservative shard hint. The local path join
is the proof that rejects terms found in different subtrees. `RuleCore` remains
the final verifier for candidates that survive.

## 6. Text joins for metavariables

The import-usage rule uses the same `$MOD` in an import specifier and in a use
site:

```yaml
rule:
  kind: identifier
  pattern: $MOD
  inside:
    stopBy: end
    kind: program
    has:
      kind: import_statement
      has:
        stopBy: end
        kind: import_specifier
        pattern: $MOD
```

The planner can use a same-text join:

```text
identifier token value -> use node ranks
same token value -> import_specifier descendant ranks
program interval contains both
```

The final verifier still enforces exact capture semantics. A utility rule with
a private metavariable environment must not leak into this optimization.

## 7. TSX relation and negation example

This codemod combines a root kind, descendant pattern, negative ancestor, and
captured rewrite:

```yaml
id: do-what-brooooooklyn-said
language: Tsx
rule:
  kind: jsx_expression
  has:
    pattern: $A && $B
  not:
    inside:
      kind: jsx_attribute
fix: "{$A ? $B : null}"
```

A conservative indexed path is:

1. route to TSX shards with `jsx_expression` and the required pattern syntax;
2. get `jsx_expression` node postings;
3. use subtree intervals to find `$A && $B` descendants;
4. use ancestor intervals to find nodes inside `jsx_attribute`;
5. subtract that negative set only when the ancestor proof is exact;
6. run exact verification to bind `$A` and `$B`;
7. revalidate the stored source range before applying the fix.

The rewrite is not stored as changed source in the index. It is produced from
the exact match and its captures.

## 8. Relation rules

Relation rules first narrow by kinds and text. Graph columns then join the
candidate sets. This is more than simple file narrowing.

Examples:

- `has`: interval join from outer nodes to inner nodes;
- `inside`: reverse interval join from inner nodes to ancestors;
- direct relation: parent equality;
- `precedes` and `follows`: sibling links;
- field relation: parent edge plus field ID;
- `nthChild`: sibling position data;
- `stopBy`: barrier-aware graph expansion.

The [graph relations document](06-graph-relations.md) gives the exact model.

## 9. Negation and constraints

Negation is safe as an index exclusion only when the inner candidate predicate
is exact. Subtracting a conservative superset can remove real matches.

Root constraints normally run after the main match and can refer to captured
metavariables. They should not be pushed down unless the compiler proves the
same semantics.

The default is:

- use positive required features for routing;
- keep uncertain negation and constraints for exact verification;
- expose the fallback in the explain plan.

## 10. Complexity table

Symbols:

- `F`: files in the selected scope;
- `N`: nodes in those files;
- `Z`: shards selected by the global router;
- `P`: entries read from intersected postings;
- `C`: candidate nodes after index filtering;
- `A`: outer relation candidates;
- `B`: inner relation candidates;
- `M`: results returned or consumed;
- `Qregex`: cost to run the regex on one candidate range;
- `Qpattern`: cost to run the exact pattern matcher on one candidate node.

The table describes warm search after the index is open.

| Rule | Baseline scan | Indexed target | Similarity to Zoekt |
|---|---:|---:|---|
| Kind | `O(N + M)` | `O(lookup + P + M)` | Faster for syntax kinds because text search has no kind posting |
| Regex with required literal | `O(total source bytes)` | `O(Z + P + C * Qregex + M)` | Same trigram narrowing idea, plus syntax scope |
| Regex without required literal | `O(total source bytes)` | Often the same worst case | Same fundamental limit |
| Pattern | `O(N * Qpattern + M)` | `O(Z + P + C * Qpattern + M)` | More exact work, but syntax and token indexes can make `C` small |
| Exact indexed pattern fast path | `O(N * Qpattern + M)` | `O(Z + P + M)` | Can beat text search for structural queries |
| `has` or `inside` | `O(N * relation walk)` | `O(Z + P + A log B + M)` or `O(Z + P + A + B + M)` | Text search cannot answer the structure relation |
| Direct parent or sibling | `O(N * relation walk)` | `O(Z + P + C + M)` | Graph edge lookup gives the syntax advantage |

`lookup` can be `O(1)` with a direct table or `O(log K)` with a sorted kind
dictionary of `K` kinds. `P` and `M` cannot disappear because the engine must
read postings and emit results.

## 11. Rough comparison with trigram-only search

There is no fixed multiplier against Zoekt. It depends on selectivity and the
amount of exact work.

- A plain required-literal regex should approach a good trigram engine.
- A pattern can be slower when many text candidates need structural checks.
- A selective structural signature can be faster because Zoekt must text-scan
  candidates and still cannot prove syntax.
- A broad query is output-bound in both systems.

The correct comparison is measured bytes, candidate counts, and latency for the
same corpus and query. A claimed `2x`, `29x`, or `200x` without those values is
not a stable property of either algorithm.
