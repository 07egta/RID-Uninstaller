/**
 * Which leftovers start out selected, and when they may be removed without being shown first.
 * Pure: no Vue, no backend, so it is tested on its own.
 */

/** `certain`: only what is proven is selected. `all`: everything is. `auto`: removed without showing the list. */
export type ReviewMode = "certain" | "all" | "auto";

export interface Found {
  certain: boolean;
  evidence: string;
  /** Files inside that look like the user's own work. */
  documents: number;
}

/** Needs nobody's judgement: proven to be the program's, or one of Windows' usage records, harmless either way. */
const clear = (l: Found) => !l.documents && (l.certain || l.evidence === "usage_record");

/** Whatever is preferred, what holds documents is only ever selected by hand; `auto` leaves doubtful finds to the user too. */
export const preselected = (l: Found, mode: ReviewMode) => (mode === "certain" ? l.certain : mode === "all" ? !l.documents : clear(l));

/**
 * Whether `found` may go without anyone having looked at it. Not when it could not be brought back, not in a forced
 * removal or while the program runs, and not when anything in it may be someone's work or another program's: a name
 * shared with one that is still installed is such a case.
 */
export function removableUnseen(found: Found[], mode: ReviewMode, now: { permanent: boolean; forced: boolean; running: boolean }): boolean {
  if (mode !== "auto" || now.permanent || now.forced || now.running) return false;
  return found.length > 0 && found.every(clear);
}
