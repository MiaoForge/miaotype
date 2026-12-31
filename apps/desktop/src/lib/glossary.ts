import type { GlossaryDto } from "../types/settings";

export type GlossaryFilter = "all" | "aliases" | "terms";

export type GlossaryRow =
  | { kind: "alias"; from: string; to: string }
  | { kind: "term"; term: string };

function matchRank(row: GlossaryRow, qLower: string): number {
  if (!qLower) return 0;
  if (row.kind === "alias") {
    const fl = row.from.toLowerCase();
    const tl = row.to.toLowerCase();
    if (tl === qLower || fl === qLower) return 0;
    if (tl.startsWith(qLower) || fl.startsWith(qLower)) return 1;
    return 2;
  }
  const tl = row.term.toLowerCase();
  if (tl === qLower) return 0;
  if (tl.startsWith(qLower)) return 1;
  return 2;
}

function sortKey(row: GlossaryRow): [string, number, string] {
  return row.kind === "alias" ? [row.to, 0, row.from] : [row.term, 1, ""];
}

/**
 * Merge, filter, deduplicate, and stably sort glossary rows.
 * Matches `crates/app/src/settings_ui/glossary.rs::build_glossary_rows`.
 */
export function buildGlossaryRows(
  glossary: GlossaryDto,
  filter: GlossaryFilter,
  query: string,
): GlossaryRow[] {
  const q = query.trim().toLowerCase();
  const rows: GlossaryRow[] = [];

  if (filter === "all" || filter === "aliases") {
    for (const [from, to] of Object.entries(glossary.aliases)) {
      if (!q || from.toLowerCase().includes(q) || to.toLowerCase().includes(q)) {
        rows.push({ kind: "alias", from, to });
      }
    }
  }

  if (filter === "all" || filter === "terms") {
    const aliasTargets =
      filter === "all" ? new Set(Object.values(glossary.aliases)) : new Set<string>();
    for (const term of glossary.terms) {
      if (aliasTargets.has(term)) continue;
      if (!q || term.toLowerCase().includes(q)) {
        rows.push({ kind: "term", term });
      }
    }
  }

  rows.sort((a, b) => {
    const ra = matchRank(a, q);
    const rb = matchRank(b, q);
    if (ra !== rb) return ra - rb;

    const [pa, ka, fa] = sortKey(a);
    const [pb, kb, fb] = sortKey(b);
    if (ka !== kb) return ka - kb;

    const pal = pa.toLowerCase();
    const pbl = pb.toLowerCase();
    if (pal !== pbl) return pal.localeCompare(pbl);
    if (pa !== pb) return pa.localeCompare(pb);

    const fal = fa.toLowerCase();
    const fbl = fb.toLowerCase();
    if (fal !== fbl) return fal.localeCompare(fbl);
    return fa.localeCompare(fb);
  });

  return rows;
}
