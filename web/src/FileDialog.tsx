import { useCallback, useEffect, useRef, useState } from "react";
import { api, type Listing } from "./api";

interface Props {
  mode: "open" | "save";
  /** Heading. Defaults to "Open pipeline" or "Save pipeline as". */
  title?: string;
  /** Folder to start in. Without it, the server's startup folder. */
  dir?: string;
  /** File name suggested in save mode. */
  name?: string;
  /** Full path of the file that is open now, shown in bold. */
  current: string | null;
  onPick: (path: string) => void;
  onCancel: () => void;
}

export function join(dir: string, name: string): string {
  return dir.endsWith("/") ? dir + name : `${dir}/${name}`;
}

function withExtension(name: string): string {
  const n = name.trim();
  return n === "" || n.endsWith(".toml") ? n : `${n}.toml`;
}

/** Open and Save-as dialog: browses folders on the machine the server runs on. */
export function FileDialog({ mode, title, dir, name, current, onPick, onCancel }: Props) {
  const [listing, setListing] = useState<Listing | null>(null);
  const [path, setPath] = useState(dir ?? "");
  const [file, setFile] = useState(name ?? "");
  const [error, setError] = useState("");

  // Only the latest folder request may update the dialog, so a slow earlier one cannot win.
  const latest = useRef(0);
  // True while the user has typed in the folder field since the last request, so an answer that
  // arrives meanwhile does not overwrite what they typed.
  const typed = useRef(false);
  const go = useCallback(async (to?: string) => {
    const request = ++latest.current;
    typed.current = false;
    try {
      const l = await api.fs(to);
      if (request !== latest.current) return;
      setListing(l);
      if (!typed.current) setPath(l.dir);
      setError("");
    } catch (e) {
      if (request !== latest.current) return;
      setError((e as Error).message);
    }
  }, []);

  useEffect(() => {
    go(dir);
  }, [go, dir]);

  const target = withExtension(file);
  const exists = listing?.files.includes(target) ?? false;

  return (
    <form
      className="file-dialog"
      onSubmit={(e) => {
        e.preventDefault();
        if (mode === "save" && listing && target) onPick(join(listing.dir, target));
      }}
    >
      <h3>{title ?? (mode === "open" ? "Open pipeline" : "Save pipeline as")}</h3>
      <div className="row">
        <button
          type="button"
          id="fs-up"
          disabled={!listing?.parent}
          onClick={() => listing?.parent && go(listing.parent)}
          aria-label="Parent folder"
        >
          ↑ Up
        </button>
        <input
          id="fs-path"
          aria-label="Folder"
          value={path}
          onChange={(e) => {
            typed.current = true;
            setPath(e.target.value);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              go(path);
            }
          }}
        />
        <button type="button" onClick={() => go(path)}>
          Go
        </button>
      </div>
      {error && <p className="warn-text">{error}</p>}
      <ul className="files">
        {listing?.dirs.map((d) => (
          <li key={`d-${d}`}>
            <button type="button" className="dir" onClick={() => go(join(listing.dir, d))}>
              <span className="entry-icon">▸</span>
              {d}/
            </button>
          </li>
        ))}
        {listing?.files.map((f) => (
          <li key={`f-${f}`}>
            <button
              type="button"
              className={`file${join(listing.dir, f) === current ? " current" : ""}`}
              onClick={() => (mode === "open" ? onPick(join(listing.dir, f)) : setFile(f))}
            >
              <span className="entry-icon">▫</span>
              {f}
            </button>
          </li>
        ))}
        {listing && listing.dirs.length + listing.files.length === 0 && (
          <li className="muted empty">No folders or pipeline files here.</li>
        )}
      </ul>
      {mode === "save" && (
        <>
          <label htmlFor="save-name">File name</label>
          <input id="save-name" autoFocus value={file} onChange={(e) => setFile(e.target.value)} />
          {exists && <p className="warn-text">{target} exists here and will be overwritten.</p>}
        </>
      )}
      <div className="modal-actions">
        <button type="button" onClick={onCancel}>
          Cancel
        </button>
        {mode === "save" && (
          <button id="save-confirm" type="submit" className="default" disabled={!listing || !file.trim()}>
            {exists ? "Overwrite" : "Save"}
          </button>
        )}
      </div>
    </form>
  );
}
