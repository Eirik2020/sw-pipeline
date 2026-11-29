import { Handle, Position, type NodeProps, type Node } from "@xyflow/react";
import type { Block, Port } from "./types";

export type BlockNodeType = Node<{ block: Block }, "block">;

/** Where a port sits on the block outline. */
export function side(p: Port): Position {
  if (p.type === "error") return Position.Bottom;
  if (p.type === "transaction") return p.dir === "out" ? Position.Top : Position.Bottom;
  return p.dir === "in" ? Position.Left : Position.Right;
}

function spread(ports: Port[], p: Port): string {
  const same = ports.filter((q) => side(q) === side(p));
  const i = same.indexOf(p);
  return `${((i + 1) * 100) / (same.length + 1)}%`;
}

export function BlockNode({ data, selected }: NodeProps<BlockNodeType>) {
  const b = data.block;
  const detail =
    b.kind === "agent"
      ? b.role
      : b.kind === "step"
        ? (b.command ?? []).join(" ")
        : b.kind === "service"
          ? (b.tools ?? []).join(", ")
          : "";
  return (
    <div className={`block kind-${b.kind}${selected ? " selected" : ""}`}>
      <div className="block-head">
        <span className="block-kind">{b.kind}</span>
        <span className="block-id">{b.id}</span>
      </div>
      {detail && <div className="block-detail">{detail}</div>}
      {b.kind === "agent" && (b.skills ?? []).length > 0 && (
        <div className="block-skills">
          {(b.skills ?? []).map((s) => (
            <span key={s} className="chip">
              {s}
            </span>
          ))}
        </div>
      )}
      {b.ports.map((p) => {
        const pos = side(p);
        const vertical = pos === Position.Left || pos === Position.Right;
        return (
          <Handle
            key={p.name}
            id={p.name}
            type={p.dir === "out" ? "source" : "target"}
            position={pos}
            className={`port port-${p.type}`}
            style={vertical ? { top: spread(b.ports, p) } : { left: spread(b.ports, p) }}
            title={`${p.name} (${p.dir}, ${p.type})`}
          >
            <span className={`port-label port-label-${pos}`}>{p.name}</span>
          </Handle>
        );
      })}
    </div>
  );
}
