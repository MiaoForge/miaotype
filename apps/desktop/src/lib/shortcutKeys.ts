export const defaults = ["Alt_R", "ALT + Space", "", ""];
export const modifiers = ["CTRL", "ALT", "SHIFT", "SUPER"];
export const symbols = ["Alt_R", "Space", ...Array.from({ length: 24 }, (_, i) => "F" + (i + 1)),
  ..."ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789", "Return", "Tab", "BackSpace", "Up", "Down", "Left", "Right"];

export function keyLabel(chord: string) {
  return chord.replace("Alt_R", "右 Alt").replace("CTRL", "Ctrl").replace("ALT", "Alt")
    .replace("SHIFT", "Shift").replace("SUPER", "Super").replace("Space", "空格").replace("Return", "Enter");
}

export function validChord(chord: string) {
  if (!chord) return true;
  const parts = chord.split(" + ");
  const key = parts.pop()!;
  if (!symbols.includes(key)) return false;
  if (key === "Alt_R") return parts.length === 0;
  return key.startsWith("F") && key.length > 1 || parts.some(m => m !== "SHIFT");
}

export function recordChord(e: Pick<KeyboardEvent, "code" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">) {
  const key = e.code.replace(/^(Key|Digit|Arrow)/, "").replace("Enter", "Return").replace("Backspace", "BackSpace");
  if (!symbols.includes(key)) return null;
  const held = [e.ctrlKey, e.altKey, e.shiftKey, e.metaKey];
  return [...modifiers.filter((_, i) => held[i]), key].join(" + ");
}
