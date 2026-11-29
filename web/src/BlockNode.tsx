import { Handle, Position, type NodeProps, type Node } from "@xyflow/react";
import type { Block, Port } from "./types";

export type BlockNodeType = Node<{ block: Block }, "block">;

/** Everything sits on this grid, so ports of aligned blocks line up and lines stay straight. */
export const GRID = 20;
const PITCH = 2 * GRID;

function terminal(b: Block): boolean {
  return b.kind === "start" || b.kind === "pass" || b.kind === "fail";
}

/** Where a port sits on the block outline. Data flows left to right, calls go up, errors go down. */
export function side(b: Block, p: Port): Position {
  if (terminal(b)) return p.dir === "in" ? Position.Left : Position.Right;
  if (p.type === "error") return p.dir === "out" ? Position.Bottom : Position.Left;
  if (p.type === "transaction") return p.dir === "out" ? Position.Top : Position.Bottom;
  return p.dir === "in" ? Position.Left : Position.Right;
}

function count(b: Block, pos: Position): number {
  return b.ports.filter((p) => side(b, p) === pos).length;
}

/** Block size in pixels: always a multiple of the port pitch, so every port lands on a grid point. */
export function size(b: Block): { w: number; h: number } {
  if (terminal(b)) return { w: 4 * GRID, h: 2 * GRID };
  const rows = Math.max(count(b, Position.Left), count(b, Position.Right), 2);
  const cols = Math.max(count(b, Position.Top), count(b, Position.Bottom), 5);
  return { w: cols * PITCH, h: rows * PITCH };
}

/** Offset of a port along its side, in pixels from the block's top-left corner. */
function offset(b: Block, p: Port): number {
  const pos = side(b, p);
  const same = b.ports.filter((q) => side(b, q) === pos);
  const { w, h } = size(b);
  const length = pos === Position.Left || pos === Position.Right ? h : w;
  return (length - PITCH * (same.length - 1)) / 2 + PITCH * same.indexOf(p);
}

const GLYPH: Partial<Record<Block["kind"], string>> = { start: "▶", pass: "✓", fail: "✕" };

export function BlockNode({ data, selected }: NodeProps<BlockNodeType>) {
  const b = data.block;
  const { w, h } = size(b);
  const detail =
    b.kind === "agent"
      ? (b.skills ?? []).join(", ") || "no skills"
      : b.kind === "step"
        ? (b.command ?? []).join(" ")
        : b.kind === "service"
          ? (b.tools ?? []).join(", ")
          : b.kind === "function" || b.kind === "subsystem"
            ? (b.source ?? "").split("/").pop() || "no file"
            : "";
  const tip = b.kind === "agent" ? b.role : detail;
  const nameLeft = count(b, Position.Bottom) > 0;
  return (
    <div
      className={`block kind-${b.kind}${selected ? " selected" : ""}`}
      style={{ width: w, height: h }}
      title={tip}
    >
      {terminal(b) ? (
        <div className="block-glyph">{GLYPH[b.kind]}</div>
      ) : (
        <div className="block-body">
          <span className="block-kind">{b.kind}</span>
          <span className="block-detail">{detail}</span>
        </div>
      )}
      <div className={`block-name${nameLeft ? " left" : ""}`}>{b.id}</div>
      {b.ports.map((p) => {
        const pos = side(b, p);
        const vertical = pos === Position.Left || pos === Position.Right;
        return (
          <Handle
            key={p.name}
            id={p.name}
            type={p.dir === "out" ? "source" : "target"}
            position={pos}
            className={`port port-${p.type}`}
            style={vertical ? { top: offset(b, p) } : { left: offset(b, p) }}
            title={`${p.name} (${p.dir}, ${p.type})`}
          >
            {!terminal(b) && <span className={`port-label port-label-${pos}`}>{p.name}</span>}
          </Handle>
        );
      })}
    </div>
  );
}
