import { useState } from "react";
import { api } from "./api";
import { ROLE_BUDGET, estTokens, type Block, type Dir, type PortType } from "./types";

interface Props {
  block: Block;
  skills: string[];
  /** Where the pipeline is saved, or null. Function blocks find their code relative to it. */
  file: string | null;
  notify: (message: string) => void;
  onChange: (b: Block) => void;
  onRename: (oldId: string, newId: string) => void;
  onDelete: () => void;
  /** Opens a subsystem's inner pipeline in the editor. */
  onOpenSubsystem: (b: Block) => void;
}

export function Inspector({
  block: b,
  skills,
  file,
  notify,
  onChange,
  onRename,
  onDelete,
  onOpenSubsystem,
}: Props) {
  const [id, setId] = useState(b.id);
  const [port, setPort] = useState({ name: "", dir: "in" as Dir, type: "context" as PortType });
  const set = (patch: Partial<Block>) => onChange({ ...b, ...patch });
  const source = b.source ?? "";

  const editCode = async () => {
    if (!file) return;
    try {
      const info = await api.fnAction("edit", file, source, b.id);
      notify(`Opened ${info.path} in VS Code`);
    } catch (e) {
      notify((e as Error).message);
    }
  };

  const syncPorts = async () => {
    if (!file) return;
    try {
      const info = await (b.kind === "subsystem" ? api.sub(file, source) : api.fn(file, source));
      if (info.problem) return notify(`${source}: ${info.problem}`);
      onChange({ ...b, ports: info.ports });
      notify(`Ports of ${b.id} updated from ${source}`);
    } catch (e) {
      notify((e as Error).message);
    }
  };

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
          <label htmlFor="block-command">Command (space separated; {"{name}"} is filled in with the pipeline input of that name)</label>
          <input
            id="block-command"
            value={(b.command ?? []).join(" ")}
            onChange={(e) => set({ command: e.target.value.split(" ").filter(Boolean) })}
          />
        </>
      )}

      {b.kind === "function" && (
        <>
          <label htmlFor="block-source">Code file (.rs for Rust, .py for Python, relative to the pipeline file)</label>
          <input id="block-source" value={source} onChange={(e) => set({ source: e.target.value })} />
          <div className="row fn-actions">
            <button id="fn-edit" disabled={!file || !source} onClick={editCode}>
              Edit in VS Code
            </button>
            <button id="fn-sync" disabled={!file || !source} onClick={syncPorts}>
              Update ports from code
            </button>
          </div>
          <p className="muted note">
            {file
              ? source.endsWith(".py")
                ? "The arguments of `def run` are the inputs. Its return value (str, or class Out) gives the outputs."
                : "The arguments of `pub fn run` are the inputs. Its return value gives the outputs."
              : "Save the pipeline first, so the code file has a folder to live in."}
          </p>
        </>
      )}

      {b.kind === "subsystem" && (
        <>
          <label htmlFor="block-source">Inner pipeline (relative to this pipeline file)</label>
          <input id="block-source" value={source} onChange={(e) => set({ source: e.target.value })} />
          <div className="row fn-actions">
            <button id="sub-open" disabled={!file || !source} onClick={() => onOpenSubsystem(b)}>
              Open subsystem
            </button>
            <button id="fn-sync" disabled={!file || !source} onClick={syncPorts}>
              Update ports from pipeline
            </button>
          </div>
          <p className="muted note">
            {file
              ? "Each start block inside is an input, each pass block an output. Double-click the block to open it."
              : "Save the pipeline first, so the inner pipeline has a folder to live in."}
          </p>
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
