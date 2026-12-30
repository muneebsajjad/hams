import { useState, type ReactNode } from "react";
import { api, type Model, type Style } from "./api";
import { IconButton, Page } from "./App";
import { CheckIcon, CrossIcon, TrashIcon } from "./icons";
import { useStore } from "./store";

export const LANGUAGES: [code: string, name: string][] = [
  ["en", "English"],
  ["auto", "Auto-detect"],
  ["ur", "Urdu"],
  ["hi", "Hindi"],
  ["ar", "Arabic"],
  ["es", "Spanish"],
  ["fr", "French"],
  ["de", "German"],
];

const STYLES: [style: Style, name: string][] = [
  ["standard", "Standard"],
  ["casual", "Casual"],
  ["veryCasual", "Very casual"],
];

export function SettingsPage() {
  const { status, entries, hotkeys, platform, inputPermission, inputHelp, updateSettings } = useStore();
  const [confirmClear, setConfirmClear] = useState(false);
  const { settings } = status;
  const active = status.models.find((m) => m.name === settings.model);
  const mac = platform === "macos";

  return (
    <Page title="Settings" subtitle="Everything runs and stays on this computer.">
      <Group title="Dictation">
        <Line label="Dictation key">
          <select value={settings.hotkey} onChange={(e) => updateSettings({ hotkey: e.target.value })}>
            {hotkeys.map((k) => (
              <option key={k.id} value={k.id}>
                {k.label}
              </option>
            ))}
          </select>
        </Line>
        <Line label="To record" hint="Escape cancels a recording.">
          <select
            aria-label="To record"
            value={settings.pressToToggle ? "toggle" : "hold"}
            onChange={(e) => updateSettings({ pressToToggle: e.target.value === "toggle" })}
          >
            <option value="hold">Hold the key</option>
            <option value="toggle">Press to start and stop</option>
          </select>
        </Line>
        <Line label="Language">
          <select
            value={active?.englishOnly ? "en" : settings.language}
            disabled={active?.englishOnly}
            onChange={(e) => updateSettings({ language: e.target.value })}
          >
            {LANGUAGES.map(([code, name]) => (
              <option key={code} value={code}>
                {name}
              </option>
            ))}
          </select>
        </Line>
        <Line label="Type into the focused app">
          <Toggle on={settings.autoPaste} onChange={(autoPaste) => updateSettings({ autoPaste })} />
        </Line>
        <Line label="Tidy long dictations" hint="From four sentences up, drops filler sounds and repeated words.">
          <Toggle on={settings.tidy} onChange={(tidy) => updateSettings({ tidy })} />
        </Line>
        <Line
          label="Spoken formatting"
          hint="Say “new line”, “new paragraph” or “bullet point” to lay out the text. English only."
        >
          <Toggle
            on={settings.spokenFormatting}
            onChange={(spokenFormatting) => updateSettings({ spokenFormatting })}
          />
        </Line>
        <Line label="Keep audio recordings">
          <Toggle on={settings.keepAudio} onChange={(keepAudio) => updateSettings({ keepAudio })} />
        </Line>
        <Line label="Start and stop sounds">
          <Toggle on={settings.sounds} onChange={(sounds) => updateSettings({ sounds })} />
        </Line>
      </Group>

      <StyleSettings />

      <Group title="Speech model">
        {status.models.map((m) => (
          <div key={m.name} className="row">
            <div className="grow">
              <div className="strong">{m.title}</div>
              <div className="muted small">
                {m.detail} · {m.sizeMb} MB
              </div>
            </div>
            <ModelControls model={m} />
          </div>
        ))}
      </Group>
      {status.modelStatus === "failed" && <p className="error small">{status.modelError}</p>}

      <Group title="Cleanup model">
        <Line
          label="Polish long dictations"
          hint="From four sentences up, a small language model on this computer fixes grammar, stumbles and self-corrections. Adds about a second."
        >
          <Toggle on={settings.polish} onChange={(polish) => updateSettings({ polish })} />
        </Line>
        {status.polishModels.map((m) => (
          <div key={m.name} className="row">
            <div className="grow">
              <div className="strong">{m.title}</div>
              <div className="muted small">
                {m.detail} · {(m.sizeMb / 1024).toFixed(1)} GB
              </div>
            </div>
            <PolishControls model={m} />
          </div>
        ))}
      </Group>
      {status.polishStatus === "failed" && <p className="error small">{status.polishError}</p>}

      {mac && (
        <Group title="Rewrite selected text">
          <Line
            label="Rewrite key"
            hint="Select text, then use this key instead of the dictation key and say how to change it: “make this shorter”, “turn it into a list”. In a terminal the result is copied, not replaced. Uses the cleanup model."
          >
            <select
              aria-label="Rewrite key"
              value={settings.editHotkey}
              onChange={(e) => updateSettings({ editHotkey: e.target.value })}
            >
              <option value="">Off</option>
              {hotkeys
                .filter((k) => k.id !== settings.hotkey)
                .map((k) => (
                  <option key={k.id} value={k.id}>
                    {k.label}
                  </option>
                ))}
            </select>
          </Line>
        </Group>
      )}
      {mac && settings.editHotkey && status.polishStatus === "missing" && (
        <p className="error small">Download the cleanup model above to use this.</p>
      )}

      <Group title="Permissions">
        <Line label="Microphone">
          <Granted ok={status.micGranted} />
          {!status.micGranted && mac && (
            <button className="button" onClick={() => api.openMicSettings()}>
              Open
            </button>
          )}
        </Line>
        <Line label={inputPermission}>
          <Granted ok={status.inputTrusted} />
          {!status.inputTrusted && mac && (
            <button className="button" onClick={() => api.requestInputAccess()}>
              Open
            </button>
          )}
          {!status.inputTrusted && (
            <button className="button" onClick={() => api.restartApp()}>
              Restart hams
            </button>
          )}
        </Line>
      </Group>
      {!status.inputTrusted && <p className="muted small">{inputHelp}</p>}

      <Group title="Data">
        <Line label="Transcripts, audio and models">
          <button className="button" onClick={() => api.openDataFolder()}>
            Show folder
          </button>
        </Line>
        <Line label={`History (${entries.length} ${entries.length === 1 ? "item" : "items"})`}>
          {confirmClear ? (
            <>
              <span className="muted small">Delete all transcripts and recordings? This cannot be undone.</span>
              <button
                className="button danger"
                onClick={() => {
                  api.clearHistory();
                  setConfirmClear(false);
                }}
              >
                Delete everything
              </button>
              <button className="button" onClick={() => setConfirmClear(false)}>
                Cancel
              </button>
            </>
          ) : (
            <button className="button danger-text" disabled={entries.length === 0} onClick={() => setConfirmClear(true)}>
              Clear…
            </button>
          )}
        </Line>
      </Group>
    </Page>
  );
}

function StyleSettings() {
  const { status, entries, platform, updateSettings } = useStore();
  const { style, appStyles } = status.settings;
  // Only macOS tells hams which app has focus.
  const perApp = platform === "macos";
  const unused = [...new Set(entries.flatMap((e) => (e.app ? [e.app] : [])))]
    .filter((app) => app !== "hams" && !appStyles.some((s) => s.app === app))
    .sort((a, b) => a.localeCompare(b));

  return (
    <Group title="Styles">
      <Line
        label={perApp ? "Default style" : "Style"}
        hint="Casual leaves off the final full stop. Very casual also writes everything in lower case."
      >
        <StyleSelect label="Default style" value={style} onChange={(style) => updateSettings({ style })} />
      </Line>
      {perApp &&
        appStyles.map((s) => (
          <Line key={s.app} label={s.app}>
            <StyleSelect
              label={`Style for ${s.app}`}
              value={s.style}
              onChange={(style) =>
                updateSettings({ appStyles: appStyles.map((x) => (x.app === s.app ? { ...x, style } : x)) })
              }
            />
            <IconButton
              label={`Use the default style in ${s.app}`}
              onClick={() => updateSettings({ appStyles: appStyles.filter((x) => x.app !== s.app) })}
            >
              <TrashIcon size={15} />
            </IconButton>
          </Line>
        ))}
      {perApp && (
        <Line label="Set a style for one app" hint="Lists the apps in your history. Dictate into an app once to see it here.">
          <select
            aria-label="Add an app"
            value=""
            disabled={unused.length === 0}
            onChange={(e) => updateSettings({ appStyles: [...appStyles, { app: e.target.value, style: "casual" }] })}
          >
            <option value="">Add an app…</option>
            {unused.map((app) => (
              <option key={app} value={app}>
                {app}
              </option>
            ))}
          </select>
        </Line>
      )}
    </Group>
  );
}

function StyleSelect(props: { label: string; value: Style; onChange: (style: Style) => void }) {
  return (
    <select aria-label={props.label} value={props.value} onChange={(e) => props.onChange(e.target.value as Style)}>
      {STYLES.map(([style, name]) => (
        <option key={style} value={style}>
          {name}
        </option>
      ))}
    </select>
  );
}

function ModelControls({ model }: { model: Model }) {
  const { status, updateSettings } = useStore();
  const progress = status.downloads[model.name];
  if (progress !== undefined) {
    return (
      <>
        <progress value={progress} max={1} />
        <span className="percent">{Math.floor(progress * 100)}%</span>
      </>
    );
  }
  if (!model.downloaded) {
    return (
      <button className="button" onClick={() => api.downloadModel(model.name)}>
        Download
      </button>
    );
  }
  if (status.settings.model === model.name) {
    return (
      <span className="ok">
        <CheckIcon />
        {status.modelStatus === "loading" ? "Loading" : "Active"}
      </span>
    );
  }
  return (
    <>
      <button className="button" onClick={() => updateSettings({ model: model.name })}>
        Use
      </button>
      <IconButton label="Delete download" onClick={() => api.deleteModel(model.name)}>
        <TrashIcon size={15} />
      </IconButton>
    </>
  );
}

function PolishControls({ model }: { model: Model }) {
  const { status, updateSettings } = useStore();
  const progress = status.downloads[model.name];
  if (progress !== undefined) {
    return (
      <>
        <progress value={progress} max={1} />
        <span className="percent">{Math.floor(progress * 100)}%</span>
      </>
    );
  }
  if (!model.downloaded) {
    return (
      <button className="button" onClick={() => api.downloadModel(model.name)}>
        Download
      </button>
    );
  }
  const chosen = status.settings.polishModel === model.name;
  return (
    <>
      {chosen && status.settings.polish ? (
        <span className="ok">
          <CheckIcon />
          {status.polishStatus === "loading" ? "Loading" : status.polishStatus === "ready" ? "Active" : "Selected"}
        </span>
      ) : (
        <button className="button" onClick={() => updateSettings({ polish: true, polishModel: model.name })}>
          Use
        </button>
      )}
      <IconButton label="Delete download" onClick={() => api.deleteModel(model.name)}>
        <TrashIcon size={15} />
      </IconButton>
    </>
  );
}

function Granted({ ok }: { ok: boolean }) {
  return (
    <span className={ok ? "ok" : "bad"}>
      {ok ? <CheckIcon /> : <CrossIcon />}
      {ok ? "Granted" : "Not granted"}
    </span>
  );
}

function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="group">
      <h2>{title}</h2>
      <div className="card">{children}</div>
    </section>
  );
}

function Line({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <div className="row">
      <span>
        {label}
        {hint && <span className="muted small hint">{hint}</span>}
      </span>
      <span className="grow" />
      {children}
    </div>
  );
}

function Toggle({ on, onChange }: { on: boolean; onChange: (on: boolean) => void }) {
  return (
    <button role="switch" aria-checked={on} className={`toggle${on ? " on" : ""}`} onClick={() => onChange(!on)}>
      <span />
    </button>
  );
}
