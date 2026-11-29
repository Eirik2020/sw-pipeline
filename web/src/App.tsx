import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ReactFlow,
  Controls,
  ConnectionLineType,
  MarkerType,
  applyNodeChanges,
  applyEdgeChanges,
  type Connection,
  type Edge,
  type EdgeChange,
  type NodeChange,
  type ReactFlowInstance,
} from "@xyflow/react";
import { api } from "./api";
import { BlockNode, GRID, type BlockNodeType } from "./BlockNode";
import { Inspector } from "./Inspector";
import { FileDialog } from "./FileDialog";
import { defaultPorts, type Block, type Kind, type Line, type Pipeline, type PortType } from "./types";

const nodeTypes = { block: BlockNode };

type Dialog =
  | { kind: "open" }
  | { kind: "saveas" }
  | { kind: "new" }
  | { kind: "discard"; what: string; then: () => void }
  | { kind: "savelib"; name: string; taken: string[] }
  | { kind: "library"; items: { name: string; pipeline: Pipeline }[] };

const LAST = "sw-pipeline.file";

function recall(): string | null {
  try {
    return localStorage.getItem(LAST);
  } catch {
    return null;
  }
}

function remember(file: string) {
  try {
    localStorage.setItem(LAST, file);
  } catch {
    // Storage can be blocked. The editor then starts from the server's startup file.
  }
}

function base(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1);
}

function dirOf(path: string): string {
  return path.slice(0, Math.max(path.lastIndexOf("/"), 1));
}

function portOf(blocks: Block[], end: string) {
  const [b, p] = end.split(".");
  const block = blocks.find((x) => x.id === b);
  return { block, port: block?.ports.find((x) => x.name === p) };
}

function toEdge(blocks: Block[], l: Line): Edge {
  const [source, sourceHandle] = l.from.split(".");
  const [target, targetHandle] = l.to.split(".");
  const { block: from, port } = portOf(blocks, l.from);
  const to = blocks.find((b) => b.id === target);
  const ty: PortType = port?.type ?? "context";
  const compacted = ty === "context" && from?.kind === "agent" && to?.kind === "agent";
  return {
    id: `${l.from}->${l.to}`,
    source,
    sourceHandle,
    target,
    targetHandle,
    type: "step",
    className: `line line-${ty}`,
    label: compacted ? "compact" : undefined,
    markerEnd:
      ty === "transaction"
        ? undefined
        : { type: MarkerType.ArrowClosed, width: 14, height: 14, color: ty === "error" ? "#b3261e" : "#000000" },
    data: { type: ty },
  };
}

function toNode(b: Block): BlockNodeType {
  return { id: b.id, type: "block", position: { x: b.x, y: b.y }, data: { block: b } };
}

export function App() {
  const [nodes, setNodes] = useState<BlockNodeType[]>([]);
  const [edges, setEdges] = useState<Edge[]>([]);
  const [skills, setSkills] = useState<string[]>([]);
  const [errors, setErrors] = useState<string[]>([]);
  const [status, setStatus] = useState("Loading…");
  const [selected, setSelected] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);
  // Values for the pipeline's inputs (its start blocks), by start block id.
  const [inputs, setInputs] = useState<Record<string, string>>({ issue: "1" });
  const [repo, setRepo] = useState(".");
  const [log, setLog] = useState<string[]>([]);
  const [running, setRunning] = useState(false);
  const [zoom, setZoom] = useState(1);
  const [file, setFile] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const [native, setNative] = useState(false);
  // Bumped when files outside the editor may have changed, to check function code again.
  const [recheck, setRecheck] = useState(0);
  // The pipelines above the open one, when it was opened as a subsystem. Outermost first.
  const [parents, setParents] = useState<string[]>([]);
  const rf = useRef<ReactFlowInstance<BlockNodeType, Edge> | null>(null);
  const logRef = useRef<HTMLPreElement>(null);

  const pipeline = useMemo<Pipeline>(
    () => ({
      block: nodes.map((n) => ({
        ...n.data.block,
        x: Math.round(n.position.x),
        y: Math.round(n.position.y),
      })),
      line: edges.map((e) => ({
        from: `${e.source}.${e.sourceHandle}`,
        to: `${e.target}.${e.targetHandle}`,
      })),
    }),
    [nodes, edges],
  );

  const show = useCallback((p: Pipeline) => {
    setNodes(p.block.map(toNode));
    setEdges(p.line.map((l) => toEdge(p.block, l)));
  }, []);

  const openFile = useCallback(
    async (path: string): Promise<boolean> => {
      try {
        const { pipeline, errors } = await api.load(path);
        show(pipeline);
        setErrors(errors);
        setFile(path);
        remember(path);
        setSelected(null);
        setDirty(false);
        setStatus(`Opened ${base(path)}`);
        setTimeout(() => rf.current?.fitView(), 50);
        return true;
      } catch (e) {
        setStatus(`Could not open ${path}: ${(e as Error).message}`);
        return false;
      }
    },
    [show],
  );

  useEffect(() => {
    api.skills().then(setSkills).catch(() => {});
    (async () => {
      const info = await api.info();
      setNative(info.native_dialogs);
      const last = recall();
      if (last && (await openFile(last))) return;
      await openFile(info.startup);
    })().catch((e) => setStatus(`Could not load the pipeline: ${e.message}`));
  }, [openFile]);

  useEffect(() => {
    if (status === "Loading…") return;
    const t = setTimeout(() => {
      api.validate(pipeline, file).then((r) => setErrors(r.errors)).catch(() => {});
    }, 300);
    return () => clearTimeout(t);
  }, [pipeline, status, file, recheck]);

  useEffect(() => {
    const onFocus = () => setRecheck((n) => n + 1);
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, []);

  useEffect(() => {
    logRef.current?.scrollTo(0, logRef.current.scrollHeight);
  }, [log]);

  const onNodesChange = useCallback((c: NodeChange<BlockNodeType>[]) => {
    setNodes((n) => applyNodeChanges(c, n));
    if (c.some((x) => x.type === "position" || x.type === "remove")) setDirty(true);
    const gone = c.flatMap((x) => (x.type === "remove" ? [x.id] : []));
    if (gone.length) setSelected((s) => (s && gone.includes(s) ? null : s));
  }, []);

  const onEdgesChange = useCallback((c: EdgeChange[]) => {
    setEdges((e) => applyEdgeChanges(c, e));
    if (c.some((x) => x.type === "remove")) setDirty(true);
  }, []);

  const blocks = pipeline.block;

  const isValidConnection = useCallback(
    (c: Connection | Edge) => {
      const from = portOf(blocks, `${c.source}.${c.sourceHandle}`).port;
      const to = portOf(blocks, `${c.target}.${c.targetHandle}`).port;
      if (!from || !to || from.dir !== "out" || to.dir !== "in" || from.type !== to.type) {
        return false;
      }
      const taken = edges.some(
        (e) =>
          (from.type === "transaction" &&
            e.source === c.source &&
            e.sourceHandle === c.sourceHandle) ||
          (to.type === "context" && e.target === c.target && e.targetHandle === c.targetHandle),
      );
      return !taken;
    },
    [blocks, edges],
  );

  const onConnect = useCallback(
    (c: Connection) => {
      const line = { from: `${c.source}.${c.sourceHandle}`, to: `${c.target}.${c.targetHandle}` };
      setEdges((e) => [...e, toEdge(blocks, line)]);
      setDirty(true);
    },
    [blocks],
  );

  const updateBlock = (b: Block) => {
    setNodes((ns) => ns.map((n) => (n.id === b.id ? { ...n, data: { block: b } } : n)));
    setEdges((es) =>
      es.filter((e) => {
        const ends = [
          [e.source, e.sourceHandle],
          [e.target, e.targetHandle],
        ];
        return ends.every(([id, h]) => id !== b.id || b.ports.some((p) => p.name === h));
      }),
    );
    setDirty(true);
  };

  const rename = (oldId: string, newId: string) => {
    if (nodes.some((n) => n.id === newId) || newId.includes(".")) {
      setStatus(`Cannot rename to "${newId}": ids must be unique and contain no dots`);
      return;
    }
    const p: Pipeline = {
      block: blocks.map((b) => (b.id === oldId ? { ...b, id: newId } : b)),
      line: pipeline.line.map((l) => ({
        from: l.from.startsWith(`${oldId}.`) ? newId + l.from.slice(oldId.length) : l.from,
        to: l.to.startsWith(`${oldId}.`) ? newId + l.to.slice(oldId.length) : l.to,
      })),
    };
    show(p);
    setSelected(newId);
    setDirty(true);
  };

  const remove = (id: string) => {
    setNodes((ns) => ns.filter((n) => n.id !== id));
    setEdges((es) => es.filter((e) => e.source !== id && e.target !== id));
    setSelected(null);
    setDirty(true);
  };

  const add = (kind: Kind, lang: "rs" | "py" = "rs") => {
    let i = 1;
    while (nodes.some((n) => n.id === `${kind}-${i}`)) i++;
    const b: Block = {
      id: `${kind}-${i}`,
      kind,
      ports: defaultPorts(kind),
      x: 200 + 2 * GRID * i,
      y: 520 + 2 * GRID * i,
      ...(kind === "agent" ? { role: "", skills: [] } : {}),
      ...(kind === "step" ? { command: [] } : {}),
      ...(kind === "service" ? { tools: [] } : {}),
      ...(kind === "function" ? { source: `functions/${kind}-${i}.${lang}` } : {}),
      ...(kind === "subsystem" ? { source: `subsystems/${kind}-${i}.toml` } : {}),
    };
    if (kind === "subsystem" && file) {
      // Start the block with a working inner pipeline: one input passed to one output.
      api
        .subCreate(file, b.source!)
        .then(() => {
          setStatus(`Created ${b.source}`);
          setRecheck((n) => n + 1);
        })
        .catch((e) => setStatus(`Could not create ${b.source}: ${e.message}`));
    }
    if (kind === "function" && file) {
      // Start the block with a working code file, so it can be wired and run straight away.
      api
        .fnAction("create", file, b.source!, b.id)
        .then(() => {
          setStatus(`Created ${b.source}`);
          setRecheck((n) => n + 1);
        })
        .catch((e) => setStatus(`Could not create ${b.source}: ${e.message}`));
    }
    setNodes((ns) => [...ns.map((n) => ({ ...n, selected: false })), { ...toNode(b), selected: true }]);
    setSelected(b.id);
    setDirty(true);
  };

  const chosen = nodes.filter((n) => n.selected);

  /** The selected blocks plus the lines that run between them, as a reusable fragment. */
  const fragment = (): Pipeline => {
    const ids = new Set(chosen.map((n) => n.id));
    return {
      block: pipeline.block.filter((b) => ids.has(b.id)),
      line: pipeline.line.filter((l) => ids.has(l.from.split(".")[0]) && ids.has(l.to.split(".")[0])),
    };
  };

  const askLibraryName = async () => {
    try {
      const items = await api.library();
      setDialog({
        kind: "savelib",
        name: chosen.length === 1 ? chosen[0].id : "",
        taken: items.map((i) => i.name),
      });
    } catch (e) {
      setStatus(`Could not read the library: ${(e as Error).message}`);
    }
  };

  const saveToLibrary = async (name: string) => {
    try {
      await api.saveToLibrary(name, fragment(), file);
      setDialog(null);
      setStatus(`Saved "${name}" to the library`);
    } catch (e) {
      setStatus(`Could not save to the library: ${(e as Error).message}`);
    }
  };

  const openLibrary = async () => {
    try {
      setDialog({ kind: "library", items: await api.library() });
    } catch (e) {
      setStatus(`Could not read the library: ${(e as Error).message}`);
    }
  };

  const removeFromLibrary = async (name: string) => {
    try {
      await api.removeFromLibrary(name);
      setDialog({ kind: "library", items: await api.library() });
    } catch (e) {
      setStatus(`Could not remove "${name}": ${(e as Error).message}`);
    }
  };

  /** Inserts a copy of a library entry, placed in the middle of the view. The backend gives it
   *  fresh ids and writes its own copy of any function code next to the pipeline. */
  const insert = async (name: string) => {
    let frag: Pipeline;
    try {
      frag = await api.insertFromLibrary(name, file, nodes.map((n) => n.id));
    } catch (e) {
      setStatus(`Could not insert "${name}": ${(e as Error).message}`);
      return;
    }
    const box = document.querySelector(".canvas")?.getBoundingClientRect();
    const centre = rf.current?.screenToFlowPosition({
      x: box ? box.left + box.width / 2 : 400,
      y: box ? box.top + box.height / 2 : 300,
    }) ?? { x: 200, y: 200 };
    const snap = (v: number) => Math.round(v / GRID) * GRID;
    const dx = snap(centre.x) - Math.min(...frag.block.map((b) => b.x));
    const dy = snap(centre.y) - Math.min(...frag.block.map((b) => b.y));
    const added = frag.block.map((b) => ({ ...b, x: b.x + dx, y: b.y + dy }));
    const all = [...blocks, ...added];
    setNodes((ns) => [
      ...ns.map((n) => ({ ...n, selected: false })),
      ...added.map((b) => ({ ...toNode(b), selected: true })),
    ]);
    setEdges((es) => [
      ...es.map((e) => ({ ...e, selected: false })),
      ...frag.line.map((l) => toEdge(all, l)),
    ]);
    setSelected(added.length === 1 ? added[0].id : null);
    setDirty(true);
    setDialog(null);
    setRecheck((n) => n + 1);
    setStatus(`Inserted "${name}" from the library`);
  };

  const saveTo = async (name: string): Promise<boolean> => {
    try {
      const r = await api.save(name, pipeline);
      setErrors(r.errors);
      setFile(name);
      remember(name);
      setDirty(false);
      setDialog(null);
      setStatus(
        r.errors.length
          ? `Saved ${base(name)} with ${r.errors.length} problem(s)`
          : `Saved ${base(name)}, pipeline is valid`,
      );
      return true;
    } catch (e) {
      setStatus(`Save failed: ${(e as Error).message}`);
      return false;
    }
  };

  /** Asks the backend for a system file dialog. Used when the editor runs as a desktop program. */
  const pickNative = async (mode: "open" | "save", name?: string): Promise<string | null> => {
    try {
      const r = await api.dialog(mode, file ? dirOf(file) : undefined, name ?? (file ? base(file) : undefined));
      return r.path;
    } catch (e) {
      setStatus(`The file dialog failed: ${(e as Error).message}`);
      return null;
    }
  };

  const saveAs = async () => {
    if (!native) return setDialog({ kind: "saveas" });
    const path = await pickNative("save");
    if (path) await saveTo(path);
  };

  const save = () => (file ? saveTo(file) : saveAs());

  /** Runs an action that replaces the diagram, asking first if there are unsaved changes. */
  const guarded = (what: string, then: () => void) => {
    if (dirty) setDialog({ kind: "discard", what, then });
    else then();
  };

  /** Writes an empty pipeline to `path` and opens it, so a new pipeline is saved from the start. */
  const createAt = async (path: string) => {
    try {
      await api.save(path, { block: [], line: [] });
    } catch (e) {
      setStatus(`Could not create ${path}: ${(e as Error).message}`);
      return;
    }
    setDialog(null);
    if (await openFile(path)) {
      setParents([]);
      setStatus(`Created ${base(path)}`);
    }
  };

  /** Opens a subsystem's inner pipeline, remembering where to go back up to. */
  const openSubsystem = async (b: Block) => {
    if (!file || !b.source) return;
    let path: string;
    try {
      const info = await api.sub(file, b.source);
      if (!info.exists) return setStatus(`${b.source} does not exist`);
      path = info.path;
    } catch (e) {
      return setStatus((e as Error).message);
    }
    // Like stepping into a subsystem in Simulink, this never loses work: the outer pipeline is
    // saved first.
    const from = file;
    if (dirty && !(await saveTo(from))) return;
    if (await openFile(path)) setParents((ps) => [...ps, from]);
  };

  /** Goes back to the pipeline at `depth` in the trail above the open one. */
  const goUp = async (depth: number) => {
    if (dirty && file && !(await saveTo(file))) return;
    if (await openFile(parents[depth])) setParents((ps) => ps.slice(0, depth));
  };

  const newFile = () =>
    guarded("start a new pipeline", async () => {
      if (!native) return setDialog({ kind: "new" });
      setDialog(null);
      const path = await pickNative("save", "pipeline.toml");
      if (path) await createAt(path);
    });

  const open = () =>
    guarded("open another pipeline", async () => {
      if (!native) return setDialog({ kind: "open" });
      setDialog(null);
      const path = await pickNative("open");
      if (path && (await openFile(path))) setParents([]);
    });

  const anySelected = nodes.some((n) => n.selected) || edges.some((e) => e.selected);
  const deleteSelected = () =>
    rf.current?.deleteElements({
      nodes: nodes.filter((n) => n.selected),
      edges: edges.filter((e) => e.selected),
    });

  useEffect(() => {
    document.title = `${file ? base(file) : "untitled"}${dirty ? " *" : ""} - sw-pipeline`;
  }, [file, dirty]);

  const saveRef = useRef(save);
  saveRef.current = save;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        saveRef.current();
      }
      if (e.key === "Escape") setDialog(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // The pipeline is called like a function: each start block is a named input.
  const starts = nodes.filter((n) => n.data.block.kind === "start").map((n) => n.id);

  const run = async () => {
    setLog([]);
    try {
      if (!file || (dirty && !(await saveTo(file)))) return;
      const { id } = await api.run(file, Object.fromEntries(starts.map((s) => [s, inputs[s] ?? ""])), repo);
      setRunning(true);
      const es = api.events(id);
      es.addEventListener("log", (e) => setLog((l) => [...l, (e as MessageEvent).data]));
      es.addEventListener("exit", (e) => {
        const code = (e as MessageEvent).data;
        setLog((l) => [...l, code === "0" ? "— run passed —" : `— run failed (exit ${code}) —`]);
        setRunning(false);
        es.close();
      });
      es.onerror = () => {
        setRunning(false);
        es.close();
      };
    } catch (e) {
      setLog([`Could not start the run: ${(e as Error).message}`]);
    }
  };

  const current = blocks.find((b) => b.id === selected);

  const state = running ? "Running" : `${status}${dirty ? " · unsaved changes" : ""}`;

  return (
    <div className="app">
      <header className="strip">
        <div className="strip-tabs">
          <span className="strip-tab active">PIPELINE</span>
          <span className="strip-title">
            {file ? base(file) : "untitled"}
            {dirty ? " *" : ""} · sw-pipeline
          </span>
        </div>
        <div className="strip-body">
          <section className="strip-section">
            <div className="strip-tools">
              <button id="file-new" className="tool" onClick={newFile}>
                <span className="tool-icon">✚</span>
                New
              </button>
              <button id="file-open" className="tool" onClick={open}>
                <span className="tool-icon">▤</span>
                Open
              </button>
              <button id="file-save" className="tool" onClick={save} disabled={!dirty && file !== null}>
                <span className="tool-icon">▣</span>
                Save
              </button>
              <button id="file-save-as" className="tool" onClick={saveAs}>
                <span className="tool-icon">▣</span>
                Save as
              </button>
            </div>
            <h4>FILE</h4>
          </section>
          <section className="strip-section">
            <div className="strip-tools">
              <button id="edit-delete" className="tool" onClick={deleteSelected} disabled={!anySelected}>
                <span className="tool-icon">✕</span>
                Delete
              </button>
              <button
                id="lib-save"
                className="tool"
                onClick={askLibraryName}
                disabled={chosen.length === 0}
                title="Save the selected blocks, and the lines between them, for reuse"
              >
                <span className="tool-icon">⇪</span>
                To library
              </button>
            </div>
            <h4>EDIT</h4>
          </section>
          <section className="strip-section">
            <div className="strip-tools" role="group" aria-label="Add block">
              {(["agent", "step", "function", "python", "subsystem", "service", "start", "pass", "fail"] as const).map((k) =>
                k === "python" ? (
                  <button key={k} className="tool" onClick={() => add("function", "py")} aria-label="Add Python function block">
                    <span className="tool-icon mini kind-function" />+ python
                  </button>
                ) : (
                  <button key={k} className="tool" onClick={() => add(k)} aria-label={`Add ${k} block`}>
                    <span className={`tool-icon mini kind-${k}`} />+ {k}
                  </button>
                ),
              )}
              <button id="lib-open" className="tool" onClick={openLibrary} title="Insert a saved block">
                <span className="tool-icon">▤</span>
                Saved
              </button>
            </div>
            <h4>LIBRARY</h4>
          </section>
          <section className="strip-section">
            <div className="strip-tools">
              <div className="fields">
                {starts.map((s) => (
                  <div className="row" key={s}>
                    <label htmlFor={`run-in-${s}`} title={`Input ${s} (a start block)`}>
                      {s}
                    </label>
                    <input
                      id={`run-in-${s}`}
                      value={inputs[s] ?? ""}
                      onChange={(e) => setInputs((v) => ({ ...v, [s]: e.target.value }))}
                    />
                  </div>
                ))}
                <div className="row">
                  <label htmlFor="run-repo">Repo</label>
                  <input id="run-repo" value={repo} onChange={(e) => setRepo(e.target.value)} />
                </div>
              </div>
              <button
                id="run-button"
                className="tool run"
                disabled={running || !file || errors.length > 0 || starts.some((s) => !inputs[s])}
                title={starts.length ? `Run ${starts.length > 1 ? "with the inputs" : "with the input"} above` : undefined}
                onClick={run}
              >
                <span className="tool-icon">▶</span>
                {running ? "Running…" : "Run"}
              </button>
            </div>
            <h4>RUN</h4>
          </section>
        </div>
      </header>

      <main className="body">
        <div className="work">
          <div className="canvas">
            {parents.length > 0 && (
              <nav className="trail" aria-label="Subsystem trail">
                {parents.map((p, i) => (
                  <span key={p}>
                    <button className="crumb" onClick={() => goUp(i)} title={p}>
                      {base(p)}
                    </button>
                    <span className="sep">›</span>
                  </span>
                ))}
                <strong title={file ?? undefined}>{file ? base(file) : "untitled"}</strong>
              </nav>
            )}
            <ReactFlow
              nodes={nodes}
              edges={edges}
              nodeTypes={nodeTypes}
              onNodesChange={onNodesChange}
              onEdgesChange={onEdgesChange}
              onConnect={onConnect}
              isValidConnection={isValidConnection}
              onNodeClick={(_, n) => setSelected(n.id)}
              onNodeDoubleClick={(_, n) => {
                if (n.data.block.kind === "subsystem") openSubsystem(n.data.block);
              }}
              zoomOnDoubleClick={false}
              onPaneClick={() => setSelected(null)}
              onMove={(_, v) => setZoom(v.zoom)}
              onInit={(inst) => {
                rf.current = inst;
                setZoom(inst.getZoom());
              }}
              deleteKeyCode={["Backspace", "Delete"]}
              connectionLineType={ConnectionLineType.Step}
              snapToGrid
              snapGrid={[GRID, GRID]}
              fitView
              minZoom={0.2}
            >
              <Controls showInteractive={false} />
            </ReactFlow>
            <div className="legend">
              <span><i className="sample line-context" /> context</span>
              <span><i className="sample line-error" /> error</span>
              <span><i className="sample line-transaction" /> transaction</span>
            </div>
          </div>
          <section className="dock">
            <h3>Diagnostics</h3>
            <pre className="log" ref={logRef}>
              {log.length === 0 && <div className="muted">No run yet.</div>}
              {log.map((l, i) => (
                <div
                  key={i}
                  className={l.includes("ERROR") || l.includes("FAIL") ? "err" : l.includes("WARNING") ? "warn" : ""}
                >
                  {l}
                </div>
              ))}
            </pre>
          </section>
        </div>

        <aside className="side">
          <h3 className="side-title">Property Inspector</h3>
          {current ? (
            <Inspector
              key={current.id}
              block={current}
              skills={skills}
              file={file}
              notify={setStatus}
              onChange={updateBlock}
              onRename={rename}
              onDelete={() => remove(current.id)}
              onOpenSubsystem={openSubsystem}
            />
          ) : (
            <p className="muted hint">
              Select a block to edit it. Drag from a port to another port of the same type to wire them. Select a
              block or a line and press Delete to remove it.
            </p>
          )}

          <section className={`checks-panel ${errors.length ? "bad" : "good"}`}>
            <h3>{errors.length ? `${errors.length} problem(s)` : "Pipeline is valid"}</h3>
            {errors.length > 0 && (
              <ul>
                {errors.map((e) => (
                  <li key={e}>{e}</li>
                ))}
              </ul>
            )}
          </section>
        </aside>
      </main>

      <footer className="statusbar">
        <span className="status" title={file ?? undefined}>
          {file ? base(file) : "untitled"}: {state}
        </span>
        <span>{Math.round(zoom * 100)}%</span>
        <span>
          {blocks.length} blocks, {pipeline.line.length} lines
        </span>
      </footer>

      {dialog && (
        <div className="modal-back" onClick={() => setDialog(null)}>
          <div className="modal" role="dialog" aria-modal="true" onClick={(e) => e.stopPropagation()}>
            {dialog.kind === "savelib" && (
              <form
                onSubmit={(e) => {
                  e.preventDefault();
                  saveToLibrary(dialog.name.trim());
                }}
              >
                <h3>Save to library</h3>
                <p className="muted">
                  {chosen.length === 1
                    ? `Block ${chosen[0].id}`
                    : `${chosen.length} blocks and the ${fragment().line.length} line(s) between them`}
                </p>
                <label htmlFor="lib-name">Name</label>
                <input
                  id="lib-name"
                  autoFocus
                  value={dialog.name}
                  onChange={(e) => setDialog({ ...dialog, name: e.target.value })}
                />
                {dialog.taken.includes(dialog.name.trim()) && (
                  <p className="warn-text">"{dialog.name.trim()}" is in the library and will be replaced.</p>
                )}
                <div className="modal-actions">
                  <button type="button" onClick={() => setDialog(null)}>
                    Cancel
                  </button>
                  <button
                    id="lib-confirm"
                    type="submit"
                    className="default"
                    disabled={!/^[A-Za-z0-9_-]+$/.test(dialog.name.trim())}
                  >
                    {dialog.taken.includes(dialog.name.trim()) ? "Replace" : "Save"}
                  </button>
                </div>
              </form>
            )}
            {dialog.kind === "library" && (
              <>
                <h3>Insert from library</h3>
                <ul className="files">
                  {dialog.items.map((item) => (
                    <li key={item.name} className="lib-item">
                      <button className="file" onClick={() => insert(item.name)}>
                        {item.name}
                        <span className="muted">
                          {" "}
                          {item.pipeline.block.length === 1
                            ? item.pipeline.block[0].kind
                            : `${item.pipeline.block.length} blocks`}
                        </span>
                      </button>
                      <button
                        className="lib-remove"
                        aria-label={`Remove ${item.name} from the library`}
                        onClick={() => removeFromLibrary(item.name)}
                      >
                        Remove
                      </button>
                    </li>
                  ))}
                  {dialog.items.length === 0 && (
                    <li className="muted empty">
                      The library is empty. Select blocks and use "To library" to save them.
                    </li>
                  )}
                </ul>
                <div className="modal-actions">
                  <button onClick={() => setDialog(null)}>Close</button>
                </div>
              </>
            )}
            {(dialog.kind === "open" || dialog.kind === "saveas" || dialog.kind === "new") && (
              <FileDialog
                mode={dialog.kind === "open" ? "open" : "save"}
                title={dialog.kind === "new" ? "New pipeline" : undefined}
                dir={file ? dirOf(file) : undefined}
                name={dialog.kind === "new" ? "" : file ? base(file) : ""}
                current={file}
                onPick={(path) => {
                  if (dialog.kind === "open") {
                    setDialog(null);
                    openFile(path).then((ok) => ok && setParents([]));
                  } else if (dialog.kind === "new") {
                    createAt(path);
                  } else {
                    saveTo(path);
                  }
                }}
                onCancel={() => setDialog(null)}
              />
            )}
            {dialog.kind === "discard" && (
              <>
                <h3>Unsaved changes</h3>
                <p>
                  {file ? base(file) : "This pipeline"} has unsaved changes. They are lost if you {dialog.what}.
                </p>
                <div className="modal-actions">
                  <button onClick={() => setDialog(null)}>Cancel</button>
                  <button id="discard-confirm" className="default" onClick={dialog.then}>
                    Discard changes
                  </button>
                </div>
              </>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
