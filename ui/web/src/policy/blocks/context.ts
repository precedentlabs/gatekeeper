import { createContext, use } from "react";

import type { Catalog } from "../catalog";

/** What every block on the canvas is drawn from besides its own settings. */
type CanvasState = {
  catalog: Catalog;
  /** Blocks on no complete path, with what is missing. */
  inert: ReadonlyMap<string, string>;
  /** Blocks whose budget does not limit some models, with their names. */
  idle: ReadonlyMap<string, ReadonlySet<string>>;
  /** Opens the block's side panel at its token limits. */
  onTokenLimits: (blockId: string) => void;
  /** While a link is dragged: its first block and the blocks it may end at. */
  linkable: ReadonlySet<string> | null;
  /** The block the server refused. */
  refused: string | undefined;
};

export const CanvasContext = createContext<CanvasState | null>(null);

export const useCanvas = () => use(CanvasContext)!;
