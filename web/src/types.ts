// Mirrors crates/core/src/model.rs. The pipeline file is the source of truth; this is only its JSON shape.

export type Kind = "start" | "step" | "agent" | "function" | "subsystem" | "service" | "pass" | "fail";
export type Dir = "in" | "out";
export type PortType = "context" | "error" | "transaction";

export interface Port {
  name: string;
  dir: Dir;
  type: PortType;
}

export interface Block {
  id: string;
  kind: Kind;
  role?: string;
  skills?: string[];
  command?: string[];
  tools?: string[];
  /** Function blocks: the Rust (.rs) or Python (.py) file with the block's code. Subsystem blocks: the inner pipeline's
   *  file. Relative to the pipeline file's folder. */
  source?: string;
  ports: Port[];
  x: number;
  y: number;
}

export interface Line {
  from: string;
  to: string;
}

export interface Pipeline {
  block: Block[];
  line: Line[];
}

export const ROLE_BUDGET = 150;

export function estTokens(s: string): number {
  return Math.ceil([...s].length / 4);
}

/** Ports every new block of a kind starts with. Users can add more in the inspector. */
export function defaultPorts(kind: Kind): Port[] {
  switch (kind) {
    case "start":
      return [{ name: "run", dir: "out", type: "context" }];
    case "step":
      return [
        { name: "in", dir: "in", type: "context" },
        { name: "out", dir: "out", type: "context" },
        { name: "fail", dir: "out", type: "error" },
      ];
    case "agent":
      return [
        { name: "in", dir: "in", type: "context" },
        { name: "out", dir: "out", type: "context" },
        { name: "fail", dir: "out", type: "error" },
        { name: "repo", dir: "out", type: "transaction" },
      ];
    case "function":
      return [
        { name: "input", dir: "in", type: "context" },
        { name: "out", dir: "out", type: "context" },
        { name: "fail", dir: "out", type: "error" },
      ];
    case "subsystem":
      return [
        { name: "input", dir: "in", type: "context" },
        { name: "output", dir: "out", type: "context" },
        { name: "fail", dir: "out", type: "error" },
      ];
    case "service":
      return [{ name: "requests", dir: "in", type: "transaction" }];
    case "pass":
      return [{ name: "in", dir: "in", type: "context" }];
    case "fail":
      return [{ name: "in", dir: "in", type: "error" }];
  }
}
