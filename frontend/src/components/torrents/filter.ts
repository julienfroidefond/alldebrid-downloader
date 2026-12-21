import type { Phase } from "../../lib";

export type Filter = "all" | "active" | "waiting" | "problem" | "done";

export const FILTER_PHASES: Record<Filter, Phase[] | null> = {
  all: null,
  active: ["local", "cloud"],
  waiting: ["waiting", "paused"],
  problem: ["problem"],
  done: ["done"],
};
