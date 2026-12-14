// Keep date-only filters, labels and unrecognized values intact.
export function localTime(value: string | null | undefined, missing = "Unavailable"): string {
  if (!value) return missing;
  if (!/T\d\d:\d\d.*(?:Z|[+-]\d\d:\d\d)$/i.test(value)) return value;
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}
