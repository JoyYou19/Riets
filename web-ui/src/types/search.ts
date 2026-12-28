import type { DefaultResponse } from "./api";
import type { RetrieveDocument } from "./document";


export const FUZZINESS = [0, 1, 2, "auto"] as const;
export type Fuzziness = (typeof FUZZINESS)[number];

export const SORT_MODES = ["blend", "strict"] as const;
export type SortMode = (typeof SORT_MODES)[number];

export const SORT_ORDERS = ["asc", "desc"] as const;
export type SortOrder = (typeof SORT_ORDERS)[number];

export const SORT_MODIFIERS = ["none", "log1p", "sqrt"] as const;
export type SortModifier = (typeof SORT_MODIFIERS)[number];


export interface FuzzyOptions {
  value: string;
  fuzziness?: Fuzziness;
  prefix_length?: number;
  max_expansions?: number;
}


export type LeafQuery =
  | { exact: string }
  | { fuzzy: string | FuzzyOptions }
  | { phrase: string};

export type CombinatorQuery =
  | { AND: QueryNode[]}
  | { OR: QueryNode[]}
  | { WAND: QueryNode[]};

export type MatchAllQuery = Record<string, never>;
export type QueryNode = LeafQuery | CombinatorQuery | MatchAllQuery | string;

export type RangeString =
  | `${number}..${number}`
  | `>=${number}`
  | `>${number}`
  | `<=${number}`
  | `<${number}`
  | `=${number}`
  | `${number}`;

export type FilterValue =
  | string
  | number
  | boolean
  | LeafQuery
  | { range: RangeString }
  | { same_element: Record<string, FilterValue> };

export type Filters = Record<string, FilterValue>;


export interface SortField {
  order?: SortOrder;
  ratio?: number;
  modifier?: SortModifier;
}

export interface Sort {
  mode?: SortMode;
  fields?: Record<string, SortField>;
}


export interface HighlightOptions {
  fragment_size?: number;
  number_of_fragments?: number;
  pre_tags?: string[];
  post_tags?: string[];
  sentence?: boolean;
}

export type HighlightKey = "*" | "$auto" | (string & {});

export interface Highlight {
  fields: Partial<Record<HighlightKey, HighlightOptions>>;
}


export interface SearchRequest {
  query?: QueryNode;
  filters?: Filters;
  search_fields?: string[];
  docs?: number;
  offset?: number;
  return_fields?: Record<string, boolean>;
  sort?: Sort;
  highlight?: Highlight;
  wildcard_enabled?: boolean;
}


export interface SearchHit extends RetrieveDocument {
  score:number,
  highlights?: Record<string, string[]>;
}

export interface SearchResponse extends DefaultResponse {
  data: SearchHit[];
}


export interface DidYouMeanRequest {
  value: string;
  search_fields?: string[];
  did_you_mean_count?: number;
  fuzziness?: Fuzziness;
}

export interface WordSuggestion {
  word: string;
  suggestions: string[];
}

export interface DidYouMeanResponse extends DefaultResponse {
  data:{
    original: string;
    corrected: string;
    suggestions: WordSuggestion[];
  };
}