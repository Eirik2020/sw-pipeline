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
} from "@xyflow/react";
import { api } from "./api";
import { BlockNode, GRID, type BlockNodeType } from "./BlockNode";
import { Inspector } from "./Inspector";
import { defaultPorts, type Block, type Kind, type Line, type Pipeline, type PortType } from "./types";

const nodeTypes = { block: BlockNode };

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
  const [issue, setIssue] = useState("1");
  const [repo, setRepo] = useState(".");
  const [log, setLog] = useState<string[]>([]);
  const [running, setRunning] = useState(false);
  const [zoom, setZoom] = useState(1);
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

  useEffect(() => {
    Promise.all([api.load(), api.skills()])
      .then(([{ pipeline, errors }, skills]) => {
        show(pipeline);
        setErrors(errors);
        setSkills(skills);
        setStatus("Loaded");
      })
      .catch((e) => setStatus(`Could not load the pipeline: ${e.message}`));
  }, [show]);

  useEffect(() => {
    if (status === "Loading…") return;
    const t = setTimeout(() => {
      api.validate(pipeline).then((r) => setErrors(r.errors)).catch(() => {});
    }, 300);
    return () => clearTimeout(t);
  }, [pipeline, status]);

  useEffect(() => {
    logRef.current?.scrollTo(0, logRef.current.scrollHeight);
  }, [log]);

  const onNodesChange = useCallback((c: NodeChange<BlockNodeType>[]) => {
    setNodes((n) => applyNodeChanges(c, n));
    if (c.some((x) => x.type === "position" || x.type === "remove")) setDirty(true);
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

  const add = (kind: Kind) => {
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
    };
    setNodes((ns) => [...ns, toNode(b)]);
    setSelected(b.id);
    setDirty(true);
  };

  const save = async () => {
    try {
      const r = await api.save(pipeline);
      setErrors(r.errors);
      setDirty(false);
      setStatus(r.errors.length ? `Saved with ${r.errors.length} problem(s)` : "Saved, pipeline is valid");
    } catch (e) {
      setStatus(`Save failed: ${(e as Error).message}`);
    }
  };

  const run = async () => {
    setLog([]);
    try {
      if (dirty) await save();
      const { id } = await api.run(Number(issue), repo);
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

  const state = running ? "Running" : dirty ? "Unsaved changes" : status;

  return (
    <div className="app">
      <header className="strip">
        <div className="strip-tabs">
          <span className="strip-tab active">PIPELINE</span>
          <span className="strip-title">sw-pipeline</span>
        </div>
        <div className="strip-body">
          <section className="strip-section">
            <div className="strip-tools">
              <button className="tool" onClick={save} disabled={!dirty}>
                <span className="tool-icon">▣</span>
                Save
              </button>
            </div>
            <h4>FILE</h4>
          </section>
          <section className="strip-section">
            <div className="strip-tools" role="group" aria-label="Add block">
              {(["agent", "step", "service", "start", "pass", "fail"] as Kind[]).map((k) => (
                <button key={k} className="tool" onClick={() => add(k)} aria-label={`Add ${k} block`}>
                  <span className={`tool-icon mini kind-${k}`} />+ {k}
                </button>
              ))}
            </div>
            <h4>LIBRARY</h4>
          </section>
          <section className="strip-section">
            <div className="strip-tools">
              <div className="fields">
                <div className="row">
                  <label htmlFor="run-issue">Issue</label>
                  <input id="run-issue" value={issue} onChange={(e) => setIssue(e.target.value)} />
                </div>
                <div className="row">
                  <label htmlFor="run-repo">Repo</label>
                  <input id="run-repo" value={repo} onChange={(e) => setRepo(e.target.value)} />
                </div>
              </div>
              <button
                id="run-button"
                className="tool run"
                disabled={running || errors.length > 0 || !/^\d+$/.test(issue)}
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
            <ReactFlow
              nodes={nodes}
              edges={edges}
              nodeTypes={nodeTypes}
              onNodesChange={onNodesChange}
              onEdgesChange={onEdgesChange}
              onConnect={onConnect}
              isValidConnection={isValidConnection}
              onNodeClick={(_, n) => setSelected(n.id)}
              onPaneClick={() => setSelected(null)}
              onMove={(_, v) => setZoom(v.zoom)}
              onInit={(rf) => setZoom(rf.getZoom())}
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
              onChange={updateBlock}
              onRename={rename}
              onDelete={() => remove(current.id)}
            />
          ) : (
            <p className="muted hint">Select a block to edit it. Drag from a port to another port of the same type to wire them.</p>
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
        <span className="status">{state}</span>
        <span>{Math.round(zoom * 100)}%</span>
        <span>
          {blocks.length} blocks, {pipeline.line.length} lines
        </span>
      </footer>
    </div>
  );
}
