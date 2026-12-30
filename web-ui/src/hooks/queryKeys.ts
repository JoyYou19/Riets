import type { AnalyzeRequest, InfoWordsRequest, LookupRequest } from "../types/document";
import type { DidYouMeanRequest, SearchRequest } from "../types/search";

// Keys are hierarchical: everything about one database starts with ["databases", db],
// so invalidating keys.database(db) refreshes its status, fields, documents and searches at once.
export const keys = {
  users: ["users"] as const,
  serverSettings: ["server-settings"] as const,
  models: ["models"] as const,
  timings: ["timings"] as const,
  // Separate root from ["databases", db] so refreshing the list doesn't refetch
  // every database's status/search too (and a database named "list" can't collide).
  databaseList: ["database-list"] as const,

  database: (db: string) => ["databases", db] as const,
  databaseStatus: (db: string) => ["databases", db, "status"] as const,
  allFields: (db: string) => ["databases", db, "all-fields"] as const,
  databaseConfig: (db: string) => ["databases", db, "config"] as const,
  databasePolicy: (db: string) => ["databases", db, "policy"] as const,
  databaseDict: (db: string) => ["databases", db, "dictionary"] as const,
  databaseBackups: (db: string) => ["databases", db, "backups"] as const,
  databaseLogs: (db: string, date?: string) => ["databases", db, "logs", date ?? "latest"] as const,
  databaseProblems: (db: string) => ["databases", db, "problems"] as const,

  databaseDiskUsage: (db: string) => ["databases", db, "disk-usage"] as const,

  analyze: (db:string, req:AnalyzeRequest) => ["databases", db, "analyze", req] as const,
  infoWords: (db:string, req: InfoWordsRequest) => ["databases", db, "info-words", req] as const,

  retrieve: (db: string, ids: string[]) => ["databases", db, "documents", "retrieve", ids] as const,
  lookup: (db: string, req: LookupRequest) => ["databases", db, "documents", "lookup", req] as const,

  search: (db: string, req: SearchRequest) => ["databases", db, "search", req] as const,
  didYouMean: (db: string, req: DidYouMeanRequest) => ["databases", db, "did-you-mean", req] as const,
};
