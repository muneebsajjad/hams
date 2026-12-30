// The floating indicator: level bars while recording, a spinner while transcribing,
// or a short notice. Invisible when there is nothing to say.
import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { useStatus } from "./store";

const BARS = 18;
const SILENT = Array<number>(BARS).fill(0);

export function Pill() {
  const status = useStatus(null);
  const [levels, setLevels] = useState(SILENT);
  const phase = status?.phase ?? "idle";

  useEffect(() => {
    const off = listen<number>("level", (e) => setLevels((old) => [...old.slice(1), e.payload]));
    return () => {
      off.then((f) => f());
    };
  }, []);

  useEffect(() => {
    if (phase !== "recording") setLevels(SILENT);
  }, [phase]);

  const [seconds, setSeconds] = useState(0);
  useEffect(() => {
    if (phase !== "recording") return;
    const started = Date.now();
    setSeconds(0);
    const timer = setInterval(() => setSeconds(Math.floor((Date.now() - started) / 1000)), 250);
    return () => clearInterval(timer);
  }, [phase]);

  if (!status || (!status.notice && phase === "idle")) return null;

  return (
    <div className="pill">
      {status.notice ? (
        <span>{status.notice}</span>
      ) : phase === "recording" ? (
        <>
          <span className={`pill-dot${status.editing ? " editing" : ""}`} />
          <span className="pill-bars">
            {levels.map((level, i) => (
              <span key={i} style={{ height: 4 + level * 20 }} />
            ))}
          </span>
          <span className={`pill-time${seconds >= status.recordingLimit - 60 ? " ending" : ""}`}>
            {Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, "0")}
          </span>
        </>
      ) : (
        <>
          <span className="spinner" />
          <span>{status.editing ? "Rewriting" : "Transcribing"}</span>
        </>
      )}
    </div>
  );
}
