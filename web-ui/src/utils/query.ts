import type { CombinatorQuery, FuzzyOptions, Fuzziness, LeafQuery, MatchAllQuery, QueryNode } from "../types/search";

// One "kind" per node, so the form needs a single type picker instead of two selects.
export const LEAF_KINDS = ["text", "exact", "fuzzy", "phrase"] as const;
export const COMBINATOR_KINDS = ["AND", "OR", "WAND"] as const;
export const MATCH_ALL = ["all"] as const;
export type LeafKind = (typeof LEAF_KINDS)[number];
export type CombinatorKind = (typeof COMBINATOR_KINDS)[number];
export type MatchAll = (typeof MATCH_ALL)[number];
export type NodeKind = LeafKind | CombinatorKind | MatchAll;

export const KIND_LABELS: Record<NodeKind, string> = {
  text: "Words",
  exact: "Exact",
  fuzzy: "Fuzzy",
  phrase: "Phrase",
  all: "All",
  AND: "All of (AND)",
  OR: "Any of (OR)",
  WAND: "Best match (WAND)",
};

export const isCombinator = (node: QueryNode): node is CombinatorQuery =>
  typeof node === "object" && ("AND" in node || "OR" in node || "WAND" in node);

export const isMatchAllQuery = (node: QueryNode): node is MatchAllQuery =>
  typeof node === "object" && node !== null && Object.keys(node).length === 0;

export const isCombinatorKind = (kind: NodeKind): kind is CombinatorKind =>
  (COMBINATOR_KINDS as readonly string[]).includes(kind);

export function kindOf(node: QueryNode): NodeKind {
  if (node === undefined) return "all";
  if (typeof node === "string") return "text";
  if (isMatchAllQuery(node)) return "all";
  if ("AND" in node) return "AND";
  if ("OR" in node) return "OR";
  if ("WAND" in node) return "WAND";
  if ("exact" in node) return "exact";
  if ("fuzzy" in node) return "fuzzy";
  return "phrase";
}

export function childrenOf(node: CombinatorQuery): QueryNode[] {
  if ("AND" in node) return node.AND;
  if ("OR" in node) return node.OR;
  return node.WAND;
}

export function makeCombinator(kind: CombinatorKind, children: QueryNode[]): CombinatorQuery {
  switch (kind) {
    case "AND":
      return { AND: children };
    case "OR":
      return { OR: children };
    case "WAND":
      return { WAND: children };
  }
}

export function textOf(node: QueryNode): string {
  if (node === undefined) return "";
  if (typeof node === "string") return node;
  if (isMatchAllQuery(node)) return "";
  if (isCombinator(node)) {
    const first = childrenOf(node)[0];
    return first === undefined ? "" : textOf(first);
  }
  if ("exact" in node) return node.exact;
  if ("phrase" in node) return node.phrase;
  if (typeof node.fuzzy === "string") return node.fuzzy;
  return node.fuzzy?.value ?? "";
}

export function makeLeaf(kind: LeafKind, text: string): QueryNode {
  switch (kind) {
    case "text":
      return text;
    case "exact":
      return { exact: text };
    case "fuzzy":
      return { fuzzy: text };
    case "phrase":
      return { phrase: text };
  }
}

/** New text, same kind. Fuzzy keeps its options (fuzziness etc.). */
export function withText(node: LeafQuery | string | undefined, text: string): QueryNode {
  if (node === undefined) return text;
  if (typeof node === "object" && "fuzzy" in node && typeof node.fuzzy === "object") {
    return { fuzzy: { ...node.fuzzy, value: text } };
  }
  return makeLeaf(kindOf(node) as LeafKind, text);
}

/**
 * Change a node's kind, keeping as much as possible:
 * - leaf → leaf: keeps the text
 * - leaf → group: the leaf becomes the group's first item
 * - group → group: keeps the items
 * - group → leaf: takes the first item's text
 */
export function convert(node: QueryNode, kind: NodeKind): QueryNode {
  if (kind === "all") return {};
  if (isCombinatorKind(kind)) {
    return makeCombinator(
      kind,
      node === undefined || isMatchAllQuery(node) ? [] : isCombinator(node) ? childrenOf(node) : [node],
    );
  }
  return makeLeaf(kind, textOf(node));
}

/** Fuzziness of a fuzzy leaf; undefined = server default. */
export function fuzzinessOf(node: QueryNode): Fuzziness | undefined {
  if (typeof node === "object" && "fuzzy" in node && typeof node.fuzzy === "object") return node.fuzzy.fuzziness;
  return undefined;
}
export function prefixLenOf(node: QueryNode): number | undefined {
  return typeof node === "object" && "fuzzy" in node && typeof node.fuzzy === "object"
    ? node.fuzzy.prefix_length
    : undefined;
}
export function maxExpansionsOf(node: QueryNode): number | undefined {
  return typeof node === "object" && "fuzzy" in node && typeof node.fuzzy === "object"
    ? node.fuzzy.max_expansions
    : undefined;
}

export function withFuzziness(node: QueryNode, fuzziness: Fuzziness | undefined): QueryNode {
  const value = textOf(node);
  const opts: FuzzyOptions =
    typeof node === "object" && "fuzzy" in node && typeof node.fuzzy === "object" ? node.fuzzy : { value };
  if (fuzziness===undefined && opts.prefix_length===undefined &&opts.max_expansions===undefined) return { fuzzy: value }; // back to the short string form
  return { fuzzy: { ...opts, value, fuzziness } };
}

export function withPrefixLen(node: QueryNode, prefix_length: number|undefined): QueryNode {
  const value = textOf(node);
  const opts: FuzzyOptions =
    typeof node === "object" && "fuzzy" in node && typeof node.fuzzy === "object" ? node.fuzzy : { value };
  if (prefix_length===undefined&& opts.fuzziness===undefined &&opts.max_expansions===undefined) return { fuzzy: value }; // back to the short string form
  return { fuzzy: { ...opts, value, prefix_length } };
}

export function withMaxExpansions(node: QueryNode, max_expansions: number|undefined): QueryNode {
  const value = textOf(node);
  const opts: FuzzyOptions =
    typeof node === "object" && "fuzzy" in node && typeof node.fuzzy === "object" ? node.fuzzy : { value };
  if (max_expansions===undefined&& opts.fuzziness===undefined &&opts.prefix_length===undefined) return { fuzzy: value }; // back to the short string form
  return { fuzzy: { ...opts, value, max_expansions } };
}



/**
 * What's actually sent: blank leaves and empty groups are dropped, and text is trimmed.
 * Returns undefined when nothing is left, i.e. nothing to search for yet.
 */
export function cleanQuery(node: QueryNode): QueryNode | undefined {
  if (node === undefined) return undefined;
  if (isMatchAllQuery(node)) return {};
  if (isCombinator(node)) {
    const kids = childrenOf(node)
      .map(cleanQuery)
      .filter((k): k is QueryNode => k !== undefined);
    return kids.length === 0 ? undefined : makeCombinator(kindOf(node) as CombinatorKind, kids);
  }
  const text = textOf(node).trim();
  if (!text) return undefined;
  if (typeof node === "object" && "fuzzy" in node && typeof node.fuzzy === "object") {
    return { fuzzy: { ...node.fuzzy, value: text } };
  }
  return makeLeaf(kindOf(node) as LeafKind, text);
}

// ---- URL storage -------------------------------------------------------------------
// Plain text goes in ?q=matrix (readable), anything structured in ?query={json}.

export function readQuery(params: URLSearchParams): QueryNode {
  const json = params.get("query");
  if (json) {
    try {
      return JSON.parse(json) as QueryNode; // hand-edited/broken URL falls through to plain text
    } catch {
      /* ignore */
    }
  }
  return params.get("q") ?? "";
}

export function writeQuery(next: URLSearchParams, node: QueryNode) {
  next.delete("q");
  next.delete("query");
  if (typeof node === "string") {
    next.set("q", node);
  } else {
    next.set("query", JSON.stringify(node));
  }
}