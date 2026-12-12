import { createContext, useContext, useEffect, useState } from "react";
import type { ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { invokeSerial } from "../ipc";

export type ThemeName = "light" | "dark" | "reading";
export type TextColorName =
  | "auto" | "white" | "black" | "yellow" | "green" | "blue" | "gray"
  | "sepia" | "brown" | "maroon" | "red" | "orange" | "olive" | "teal" | "navy" | "purple";

// These are fixed hexes laid over whichever theme is active, so every colour
// favours one theme or the other. Pure yellow and green were not merely harsh
// on the light background, they measured 1.02:1 and 1.26:1 — invisible — so
// they are darkened until they clear the 4.5:1 body-text threshold. The cost is
// that they are now weaker on dark than the pure hues were, and the same goes
// for the darks like navy and maroon on light. There is no single value that
// reads on both; "auto" remains the right choice when switching themes.
export const TEXT_COLOR_HEX: Record<Exclude<TextColorName, "auto">, string> = {
  white: "#ffffff",
  black: "#000000",
  yellow: "#8a6d00",
  green: "#1a7f37",
  blue: "#0000ff",
  gray: "#808080",
  // New ones, chosen to stay legible on the light themes rather than pure hues.
  sepia: "#704214",
  brown: "#8b4513",
  maroon: "#800000",
  red: "#cc0000",
  orange: "#d2691e",
  olive: "#556b2f",
  // Measured 4.38:1 on light and 3.96:1 on dark — below threshold on both.
  teal: "#0b6e6e",
  navy: "#000080",
  purple: "#663399",
};

export const TEXT_COLOR_ORDER: TextColorName[] = [
  "auto", "black", "white", "gray", "sepia", "brown", "maroon", "red",
  "orange", "yellow", "green", "olive", "teal", "blue", "navy", "purple",
];

interface ThemeContextValue {
  theme: ThemeName;
  setTheme: (t: ThemeName) => void;
  textColor: TextColorName;
  setTextColor: (c: TextColorName) => void;
}

const ThemeContext = createContext<ThemeContextValue>({
  theme: "light",
  setTheme: () => {},
  textColor: "auto",
  setTextColor: () => {},
});

export function useTheme() {
  return useContext(ThemeContext);
}

function applyTheme(theme: ThemeName) {
  const root = document.documentElement;
  root.dataset.theme = theme;
}

export function ThemeProvider({ children }: { children: ReactNode }) {
  const [theme, setThemeState] = useState<ThemeName>("light");
  const [textColor, setTextColorState] = useState<TextColorName>("auto");

  useEffect(() => {
    invoke<string>("get_setting", { key: "theme" })
      .then((stored) => {
        if (stored === "dark" || stored === "reading" || stored === "light") {
          setThemeState(stored);
        }
      })
      .catch(() => {});
  }, []);

  useEffect(() => {
    invoke<string>("get_setting", { key: "textColor" })
      .then((stored) => {
        if (stored && TEXT_COLOR_ORDER.includes(stored as TextColorName)) {
          setTextColorState(stored as TextColorName);
        }
      })
      .catch(() => {});
  }, []);

  useEffect(() => {
    applyTheme(theme);
    const root = document.documentElement;
    // "auto" inherits the active theme's own text color.
    root.style.setProperty(
      "--text-color",
      textColor === "auto" ? "var(--text)" : TEXT_COLOR_HEX[textColor],
    );
  }, [theme, textColor]);

  const setTheme = (t: ThemeName) => {
    setThemeState(t);
    invokeSerial("set_setting", { key: "theme", value: t }).catch(() => {});
  };

  const setTextColor = (c: TextColorName) => {
    setTextColorState(c);
    invokeSerial("set_setting", { key: "textColor", value: c }).catch(() => {});
  };

  return (
    <ThemeContext.Provider value={{ theme, setTheme, textColor, setTextColor }}>
      {children}
    </ThemeContext.Provider>
  );
}
