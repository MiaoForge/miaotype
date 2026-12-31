import { expect, it } from "vitest";
import { defaults, keyLabel, recordChord, validChord } from "../lib/shortcutKeys";

it("records physical keys with consistent modifier order", () => {
  const event = { code: "KeyK", ctrlKey: true, altKey: false, shiftKey: true, metaKey: false };
  expect(recordChord(event)).toBe("CTRL + SHIFT + K");
  expect(recordChord({ ...event, code: "ControlRight" })).toBeNull();
  expect(keyLabel(defaults[1])).toBe("Alt + 空格");
  expect(keyLabel(defaults[0])).toBe("右 Alt");
});

it("permits clearing and prevents capturing ordinary typing", () => {
  for (const key of [...defaults, "F12", "SUPER + K"]) expect(validChord(key)).toBe(true);
  for (const key of ["F", "SHIFT + A", "Space", "CTRL + Alt_R"]) expect(validChord(key)).toBe(false);
});
