import { invoke } from "@tauri-apps/api/core";
import { Fragment, useEffect, useRef, useState } from "react";
import { defaults, keyLabel, modifiers, recordChord, symbols, validChord } from "../lib/shortcutKeys";
import { Divider, PageCard } from "./Controls";

const actions = ["语音听写", "划词语音指令", "取消听写", "展开草稿"];

function Editor({ keys, index, close, saved }: {
  keys: string[]; index: number; close: () => void; saved: (keys: string[]) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [key, setKey] = useState(keys[index]);
  const [recording, setRecording] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const parts = key.split(" + ");
  const symbol = parts.pop()!;
  const conflict = keys.findIndex((k, i) => key && k === key && i !== index);
  const issue = conflict >= 0 ? "已用于" + actions[conflict] : !validChord(key) ? "请加上 Ctrl、Alt 或 Super" : error;
  const choose = (next: string) => { setKey(next); setError(""); setRecording(false); };

  useEffect(() => {
    const d = dialog.current!;
    d.showModal();
    return () => d.close();
  }, []);

  async function apply() {
    setBusy(true);
    const next = keys.slice();
    next[index] = key;
    try {
      saved(await invoke<string[]>("desktop_shortcuts", { change: [keys, next] }));
    } catch (err) {
      setError(String(err));
      setBusy(false);
    }
  }

  return (
    <dialog ref={dialog} className="shortcut-dialog" aria-label={actions[index]}
      onCancel={e => { e.preventDefault(); if (!busy) close(); }}
      onKeyDown={e => {
        if (busy || !recording || e.key === "Escape") return;
        if (e.key === "Tab" && !e.ctrlKey && !e.altKey) {
          setRecording(false);
          return;
        }
        e.preventDefault();
        if (e.repeat || /^(Control|Shift|Meta|Alt)(Left|Right)$/.test(e.code)) return;
        const chord = recordChord(e.nativeEvent);
        if (chord) choose(chord);
        else setError("暂不支持这个按键，请从下方选择");
      }}
      onKeyUp={e => { if (recording && e.code === "AltRight" && !busy) choose("Alt_R"); }}>
      <div className="card">
        <div className="card-head"><span className="card-title">{actions[index]}</span>
          <span className="subtle">Esc 取消</span></div>
        <button type="button" disabled={busy} className="btn shortcut-capture" aria-pressed={recording}
          onClick={() => { setRecording(true); setError(""); }}>
          {recording ? "请按下新的快捷键…" : keyLabel(key) || "未设置"}
        </button>
        <span className="muted">已绑定的按键可能触发系统操作，可用鼠标选择。</span>
        <div className="shortcut-picker" onPointerDown={() => setRecording(false)}>
          {modifiers.map(m => <button type="button" key={m} disabled={busy} aria-pressed={parts.includes(m)}
            className="btn btn-secondary" onClick={() => choose([...modifiers.filter(x => x === m ? !parts.includes(x) : parts.includes(x)), !symbol || symbol === "Alt_R" ? "Space" : symbol].join(" + "))}>{keyLabel(m)}</button>)}
          <select className="select" value={symbol} disabled={busy} aria-label="主键"
            onChange={e => choose(e.target.value === "Alt_R" ? "Alt_R" : [...parts, e.target.value].join(" + "))}>
            <option value="" disabled>选键</option>
            {symbols.map(s => <option key={s} value={s}>{keyLabel(s)}</option>)}
          </select>
        </div>
        <span role="status" className={issue ? "error-text" : "subtle"}>{issue || "应用后将重载 Hyprland 并核对绑定。"}</span>
        <div className="card-head">
          <div className="card-row-left">
            <button className="btn btn-secondary" disabled={busy} onClick={() => choose(defaults[index])}>恢复默认</button>
            <button className="btn btn-secondary" disabled={busy} onClick={() => choose("")}>清除</button>
          </div>
          <div className="card-row-right">
            <button className="btn btn-secondary" disabled={busy} onClick={close}>取消</button>
            <button className="btn btn-accent" disabled={busy || recording || key === keys[index] || conflict >= 0 || !validChord(key)}
              onClick={() => void apply()}>{busy ? "应用中…" : "应用"}</button>
          </div>
        </div>
      </div>
    </dialog>
  );
}

export function ShortcutEditor({ enabled }: { enabled: boolean }) {
  const [keys, setKeys] = useState<string[] | null>(null);
  const [message, setMessage] = useState("");
  const [index, setIndex] = useState<number | null>(null);
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    let active = true;
    setMessage("正在读取快捷键…");
    setKeys(null);
    void invoke<string[]>("desktop_shortcuts", { change: null }).then(value => {
      if (active) { setKeys(value); setMessage("Hyprland"); }
    }).catch(err => { if (active) setMessage(String(err)); });
    return () => { active = false; };
  }, [refresh]);
  return (
    <PageCard>
      <div className="card-head">
        <span className="card-title">全局快捷键</span>
        <div className="card-row-right">
          <span className="muted" role="status">{message}</span>
          <button className="btn btn-secondary" onClick={() => setRefresh(r => r + 1)}>刷新</button>
        </div>
      </div>
      {keys?.map((key, i) => <Fragment key={actions[i]}>
        {i > 0 && <Divider />}
        <div className="card-row">
          <span>{actions[i]}{i === 1 && !enabled && <span className="subtle"> · 功能已关闭</span>}</span>
          <button className="btn btn-secondary shortcut-key" aria-label={actions[i] + "，" + (keyLabel(key) || "未设置") + "，点击修改"}
            onClick={() => setIndex(i)}>{keyLabel(key) || "＋ 设置"}</button>
        </div>
      </Fragment>)}
      {keys && index !== null && <Editor keys={keys} index={index} close={() => setIndex(null)}
        saved={updated => { setKeys(updated); setIndex(null); setMessage("已核对 Hyprland 绑定"); }} />}
    </PageCard>
  );
}
