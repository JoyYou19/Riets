export const formatNumber = (n: number | null | undefined) =>
  n == null || !Number.isFinite(n) ? "-" : n.toLocaleString();

export const formatMs = (ms: number | null | undefined) => {
  if (ms == null || !Number.isFinite(ms)) return "-";
  return ms < 1 ? `${ms.toFixed(2)} ms` : ms < 1000 ? `${ms.toFixed(1)} ms` : `${(ms / 1000).toFixed(2)} s`;
};

export function formatEta(seconds: number|null) {
  if (seconds == null) return "-";
  if (!Number.isFinite(seconds) || seconds <= 0) return "-";
  const m = Math.floor(seconds / 60);
  const s = Math.round(seconds % 60);
  return m > 0 ? `${m}m ${s}s` : `${s}s`;
}

export const fractionToPercent = (f: number) => Math.round(f);
