import { useState } from "react";
import { ROLE_BUDGET, estTokens, type Block, type Dir, type PortType } from "./types";

interface Props {
  block: Block;
  skills: string[];
  onChange: (b: Block) => void;
  onRename: (oldId: string, newId: string) => void;
  onDelete: () => void;
}

export function Inspector({ block: b, skills, onChange, onRename, onDelete }: Props) {
  const [id, setId] = useState(b.id);
  const [port, setPort] = useState({ name: "", dir: "in" as Dir, type: "context" as PortType });
  const set = (patch: Partial<Block>) => onChange({ ...b, ...patch });
  const roleTokens = estTokens(`Job role: ${b.role ?? ""}\nYour input context is on stdin.`);

  return (
    <div className="inspector" key={b.id}>
      <h2>
        <span className="block-kind">{b.kind}</span> {b.id}
      </h2>

      <label htmlFor="block-id">Block id</label>
      <div className="row">
        <input id="block-id" value={id} onChange={(e) => setId(e.target.value)} />
        <button disabled={!id || id === b.id} onClick={() => onRename(b.id, id)}>
          Rename
        </button>
      </div>

      {b.kind === "agent" && (
        <>
          <label htmlFor="block-role">
            Job role{" "}
            <span className={roleTokens > ROLE_BUDGET ? "over" : "muted"}>
              ~{roleTokens} / {ROLE_BUDGET} tokens
            </span>
          </label>
          <textarea
            id="block-role"
            rows={4}
            value={b.role ?? ""}
            onChange={(e) => set({ role: e.target.value })}
          />
          <label>Skills</label>
          <div className="checks">
            {skills.map((s) => (
              <label key={s} className="check">
                <input
                  type="checkbox"
                  checked={(b.skills ?? []).includes(s)}
                  onChange={(e) =>
                    set({
                      skills: e.target.checked
                        ? [...(b.skills ?? []), s]
                        : (b.skills ?? []).filter((x) => x !== s),
                    })
                  }
                />
                {s}
              </label>
            ))}
          </div>
        </>
      )}

      {b.kind === "step" && (
        <>
          <label htmlFor="block-command">Command (space separated, {"{n}"} and {"{branch}"} are filled in)</label>
          <input
            id="block-command"
            value={(b.command ?? []).join(" ")}
            onChange={(e) => set({ command: e.target.value.split(" ").filter(Boolean) })}
          />
        </>
      )}

      {b.kind === "service" && (
        <>
          <label htmlFor="block-tools">Tools granted to agents wired here (comma separated)</label>
          <input
            id="block-tools"
            value={(b.tools ?? []).join(", ")}
            onChange={(e) =>
              set({ tools: e.target.value.split(",").map((t) => t.trim()).filter(Boolean) })
            }
          />
        </>
      )}

      <label>Ports</label>
      <table className="ports">
        <tbody>
          {b.ports.map((p) => (
            <tr key={p.name}>
              <td>{p.name}</td>
              <td className="muted">{p.dir}</td>
              <td>
                <span className={`swatch port-${p.type}`} /> {p.type}
              </td>
              <td>
                <button
                  className="link"
                  aria-label={`Remove port ${p.name}`}
                  onClick={() => set({ ports: b.ports.filter((q) => q.name !== p.name) })}
                >
                  Remove
                </button>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      <div className="row">
        <input
          id="port-name"
          placeholder="new port"
          value={port.name}
          onChange={(e) => setPort({ ...port, name: e.target.value })}
        />
        <select
          id="port-dir"
          value={port.dir}
          onChange={(e) => setPort({ ...port, dir: e.target.value as Dir })}
        >
          <option value="in">in</option>
          <option value="out">out</option>
        </select>
        <select
          id="port-type"
          value={port.type}
          onChange={(e) => setPort({ ...port, type: e.target.value as PortType })}
        >
          <option value="context">context</option>
          <option value="error">error</option>
          <option value="transaction">transaction</option>
        </select>
        <button
          disabled={!port.name || b.ports.some((p) => p.name === port.name)}
          onClick={() => {
            set({ ports: [...b.ports, port] });
            setPort({ ...port, name: "" });
          }}
        >
          Add
        </button>
      </div>

      <button className="danger" onClick={onDelete}>
        Delete block
      </button>
    </div>
  );
}
