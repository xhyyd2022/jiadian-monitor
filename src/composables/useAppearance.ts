import { computed, reactive, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { ElMessageBox } from "element-plus";
import { open } from "@tauri-apps/plugin-dialog";
import {
  argbFromHex,
  Blend,
  Contrast,
  hexFromArgb,
  Hct,
  MaterialDynamicColors,
  SchemeContent,
  SchemeExpressive,
  SchemeFidelity,
  SchemeFruitSalad,
  SchemeMonochrome,
  SchemeNeutral,
  SchemeRainbow,
  SchemeTonalSpot,
  SchemeVibrant,
  type DynamicScheme,
} from "@material/material-color-utilities";
import { useSettings } from "./useSettings";

export type ColorMode = "standard" | "advanced";

/**
 * M3 自带的几种取色风格；同一颗种子色换算法会得到完全不同的气质。
 * 这些算法直接来自 Material Color Utilities，不是自己拍脑袋的调色。
 */
export const MATERIAL_ALGORITHMS = [
  { id: "tonal", label: "柔和", hint: "低饱和，耐看" },
  { id: "vibrant", label: "鲜艳", hint: "颜色更跳，更有活力" },
  { id: "expressive", label: "个性", hint: "配色更有对比感" },
  { id: "fidelity", label: "还原", hint: "接近你选的颜色" },
  { id: "content", label: "沉稳", hint: "把主色融入卡片背景" },
  { id: "monochrome", label: "黑白", hint: "纯灰阶，只分明暗" },
  { id: "neutral", label: "素雅", hint: "接近灰白，安静克制" },
  { id: "rainbow", label: "多彩", hint: "层次丰富，更活泼" },
  { id: "fruit", label: "鲜活", hint: "高饱和、多色搭配" },
] as const;

export type AlgorithmId = (typeof MATERIAL_ALGORITHMS)[number]["id"];

const ALGORITHM_IDS = MATERIAL_ALGORITHMS.map((a) => a.id);

type SchemeCtor = new (hct: Hct, dark: boolean, contrast: number) => DynamicScheme;

const SCHEMES: Record<AlgorithmId, SchemeCtor> = {
  tonal: SchemeTonalSpot,
  vibrant: SchemeVibrant,
  expressive: SchemeExpressive,
  fidelity: SchemeFidelity,
  content: SchemeContent,
  monochrome: SchemeMonochrome,
  neutral: SchemeNeutral,
  rainbow: SchemeRainbow,
  fruit: SchemeFruitSalad,
};

/**
 * 主题：`Theme/theme.toml` + 同目录的一张背景图。
 *
 * 配色用 Material 3 的 HCT 算法从种子色生成整套深/浅色板（成熟、可访问），
 * 生成后每一项仍可手动覆盖。图片缩放/位置、不透明度也写在同一份 TOML 里，
 * 用户可以直接备份、编辑、分享整个 Theme 文件夹。
 */
export interface Palette {
  bg: string;
  side: string;
  panel: string;
  line: string;
  fg: string;
  sub: string;
  accent: string;
  button: string;
  buttonHover: string;
  danger: string;
  ok: string;
  warn: string;
}

export interface ThemeConfig {
  name: string;
  seed: string;
  mode: ColorMode;
  algorithm: AlgorithmId;
  image: string;
  imageFit: "cover" | "contain" | "fill" | "tile";
  imageX: number;
  imageY: number;
  opacity: number;
  dark: Palette;
  light: Palette;
}

interface ThemeData {
  config: ThemeConfig;
  image: number[] | null;
  dir: string;
  exists: boolean;
}

export const DARK_DEFAULT: Palette = {
  bg: "#11151c",
  side: "#141a22",
  panel: "#1c2430",
  line: "#344155",
  fg: "#f1f5f9",
  sub: "#bac5d3",
  accent: "#619aff",
  button: "#242e3d",
  buttonHover: "#2d3a4b",
  danger: "#f87171",
  ok: "#34d399",
  warn: "#fbbf24",
};

export const LIGHT_DEFAULT: Palette = {
  bg: "#f4f6f9",
  side: "#fbfcfe",
  panel: "#ffffff",
  line: "#dce2ea",
  fg: "#202733",
  sub: "#596579",
  accent: "#2563eb",
  button: "#f1f4f8",
  buttonHover: "#e6ebf2",
  danger: "#dc2626",
  ok: "#059669",
  warn: "#d97706",
};

/** 出厂默认种子色，对应 `styles.css` 里的默认配色。 */
export const DEFAULT_SEED = "#619aff";

function defaultConfig(): ThemeConfig {
  return {
    name: "自定义主题",
    seed: DEFAULT_SEED,
    mode: "standard",
    algorithm: "tonal",
    image: "",
    imageFit: "cover",
    imageX: 50,
    imageY: 50,
    opacity: 94,
    dark: { ...DARK_DEFAULT },
    light: { ...LIGHT_DEFAULT },
  };
}

const { theme, settingsReady } = useSettings();

const config = reactive<ThemeConfig>(defaultConfig());
const themeDir = ref("");
const themeExists = ref(false);
const themeReady = ref(false);
const themeError = ref("");
const themeSaving = ref(false);
const imageUrl = ref("");
const imageError = ref("");
const imageBusy = ref(false);

const currentPalette = computed<Palette>(() =>
  theme.value === "dark" ? config.dark : config.light,
);
const hasImage = computed(() => !!imageUrl.value);
const themeFilePath = computed(() => {
  if (!themeDir.value) return "Theme\\theme.toml";
  return `${themeDir.value.replace(/[\\/]+$/, "")}\\theme.toml`;
});
const imageName = computed(() => config.image || "未选择（使用窗口背景色）");

function isHex(v: string): boolean {
  return /^#[0-9a-fA-F]{6}$/.test(v);
}

function hex(argb: number): string {
  return hexFromArgb(argb).slice(0, 7).toLowerCase();
}

function accentOn(hexColor: string): string {
  const tone = Hct.fromInt(argbFromHex(hexColor)).tone;
  const darkTextTone = Hct.fromInt(argbFromHex("#08111c")).tone;
  const lightTextTone = 100;
  return Contrast.ratioOfTones(tone, darkTextTone) >= Contrast.ratioOfTones(tone, lightTextTone)
    ? "#08111c"
    : "#ffffff";
}

/** 保持色相与色度，按 HCT Tone 调整明度以确保相对底色的对比度达标。 */
function ensureContrast(fgArgb: number, bgTone: number, minRatio: number, dark: boolean): string {
  const hct = Hct.fromInt(fgArgb);
  if (Contrast.ratioOfTones(hct.tone, bgTone) >= minRatio) return hex(fgArgb);
  const targetTone = dark
    ? Contrast.lighterUnsafe(bgTone, minRatio)
    : Contrast.darkerUnsafe(bgTone, minRatio);
  return hex(Hct.from(hct.hue, hct.chroma, targetTone).toInt());
}

const COLOR_VARS: Record<keyof Palette, string> = {
  bg: "--bg",
  side: "--side",
  panel: "--panel",
  line: "--line",
  fg: "--fg",
  sub: "--sub",
  accent: "--accent",
  button: "--btn",
  buttonHover: "--btn-hover",
  danger: "--danger",
  ok: "--ok",
  warn: "--warn",
};

function bgSize(fit: ThemeConfig["imageFit"]): string {
  if (fit === "contain") return "contain";
  if (fit === "fill") return "100% 100%";
  if (fit === "tile") return "auto";
  return "cover";
}

function applyAppearance(): void {
  const root = document.documentElement;
  const p = currentPalette.value;
  for (const [key, cssVar] of Object.entries(COLOR_VARS) as [keyof Palette, string][]) {
    const value = p[key];
    if (isHex(value)) root.style.setProperty(cssVar, value.toLowerCase());
    else root.style.removeProperty(cssVar);
  }
  root.style.setProperty("--on-accent", accentOn(isHex(p.accent) ? p.accent : "#619aff"));
  const alpha = Math.max(10, Math.min(100, Number(config.opacity) || 94)) / 100;
  root.style.setProperty("--ui-alpha", String(alpha));
  root.style.setProperty("--app-bg-image", imageUrl.value ? `url("${imageUrl.value}")` : "none");
  root.style.setProperty("--app-bg-size", bgSize(config.imageFit));
  root.style.setProperty("--app-bg-position", `${config.imageX}% ${config.imageY}%`);
  root.style.setProperty("--app-bg-repeat", config.imageFit === "tile" ? "repeat" : "no-repeat");
  root.style.setProperty("--app-bg-veil", imageUrl.value ? "0.22" : "0");
}

function paletteFrom(seed: string, dark: boolean, algorithm: AlgorithmId): Palette {
  const seedArgb = argbFromHex(seed);
  const scheme = new SCHEMES[algorithm](Hct.fromInt(seedArgb), dark, 0);
  const c = new MaterialDynamicColors();
  const argb = (role: { getArgb(s: DynamicScheme): number }): number => role.getArgb(scheme);
  const tone = (role: { getArgb(s: DynamicScheme): number }): string => hex(argb(role));

  // 深/浅模式统一保留 M3 surface 色阶：浅色不用 surfaceContainerLowest（Tone 100 纯白，会丢失主题色相）。
  const bgArgb = argb(c.background());
  const sideArgb = argb(c.surfaceContainerLow());
  const panelArgb = argb(c.surfaceContainer());
  const panelTone = Hct.fromInt(panelArgb).tone;

  // 语义色：单色模式保持经典红/绿/黄辨识度，其余算法用 Blend.harmonize 温和靠拢主题色相。
  const rawOk = argbFromHex(dark ? DARK_DEFAULT.ok : LIGHT_DEFAULT.ok);
  const rawWarn = argbFromHex(dark ? DARK_DEFAULT.warn : LIGHT_DEFAULT.warn);
  const rawDanger = argb(c.error());
  const harmonize = (color: number) =>
    algorithm === "monochrome" ? color : Blend.harmonize(color, seedArgb);

  return {
    bg: hex(bgArgb),
    side: hex(sideArgb),
    panel: hex(panelArgb),
    line: ensureContrast(argb(c.outlineVariant()), panelTone, dark ? 1.5 : 1.35, dark),
    fg: ensureContrast(argb(c.onBackground()), panelTone, 7.0, dark),
    sub: ensureContrast(argb(c.onSurfaceVariant()), panelTone, 4.8, dark),
    accent: ensureContrast(argb(c.primary()), panelTone, 4.5, dark),
    button: tone(c.surfaceContainerHigh()),
    buttonHover: tone(c.surfaceContainerHighest()),
    danger: ensureContrast(harmonize(rawDanger), panelTone, 4.5, dark),
    ok: ensureContrast(harmonize(rawOk), panelTone, 4.5, dark),
    warn: ensureContrast(harmonize(rawWarn), panelTone, 4.5, dark),
  };
}

/** 选种子色即生成整套深/浅色板，不需要再点“确定”。 */
function generateFromSeed(seed: string): void {
  if (!isHex(seed)) return;
  const s = seed.toLowerCase();
  config.seed = s;
  config.mode = "standard";
  Object.assign(config.dark, paletteFrom(s, true, config.algorithm));
  Object.assign(config.light, paletteFrom(s, false, config.algorithm));
  applyAppearance();
}

function setSeed(value: string | null | undefined): void {
  if (!value || !isHex(value)) return;
  // 默认色点走「恢复出厂配色」，不是用算法从种子生成：
  // 出厂配色是手调的，从种子生成出来的那套和它对不上，同一个“默认”会有两种样子。
  if (value.toLowerCase() === DEFAULT_SEED) {
    resetColors();
    return;
  }
  generateFromSeed(value);
}

function setMode(value: ColorMode): void {
  if (value === "standard") {
    config.mode = "standard";
    generateFromSeed(config.seed);
    return;
  }
  // 高级模式保留当前颜色，之后所有改动都以手动值为准。
  config.mode = "advanced";
}

function setAlgorithm(value: AlgorithmId): void {
  if (!ALGORITHM_IDS.includes(value)) return;
  config.algorithm = value;
  if (config.mode === "standard") generateFromSeed(config.seed);
  else applyAppearance();
}

const seedColor = computed(() => (isHex(config.seed) ? config.seed : DEFAULT_SEED));

function setColor(key: keyof Palette, value: string | null): void {
  const p = currentPalette.value;
  p[key] = value && isHex(value) ? value.toLowerCase() : "";
  applyAppearance();
}

function resetMode(): void {
  if (config.mode === "standard") {
    generateFromSeed(config.seed);
    return;
  }
  const p = currentPalette.value;
  Object.assign(p, theme.value === "dark" ? DARK_DEFAULT : LIGHT_DEFAULT);
  applyAppearance();
}

/** 只恢复配色：种子色、算法、标准模式、深/浅两套色板。 */
function resetColors(): void {
  config.seed = DEFAULT_SEED;
  config.mode = "standard";
  config.algorithm = "tonal";
  Object.assign(config.dark, DARK_DEFAULT);
  Object.assign(config.light, LIGHT_DEFAULT);
  applyAppearance();
}

/**
 * 恢复默认主题：配色、不透明度、背景图都回到默认。
 * 主题名保留——那是这份主题的标签，不参与“恢复默认”的语义。
 */
async function resetAll(): Promise<void> {
  resetColors();
  config.opacity = 94;
  if (config.image || imageUrl.value) {
    try {
      await invoke("theme_clear_image");
    } catch {
      /* 文件删不掉不影响把配置清空 */
    }
    config.image = "";
    if (imageUrl.value) URL.revokeObjectURL(imageUrl.value);
    imageUrl.value = "";
  }
  applyAppearance();
  await saveNow();
}

let saveTimer: ReturnType<typeof setTimeout> | undefined;
let saveSeq = 0;
let savedSeq = 0;

async function saveNow(): Promise<void> {
  const seq = ++saveSeq;
  themeSaving.value = true;
  const snapshot = JSON.parse(JSON.stringify(config)) as ThemeConfig;
  try {
    await invoke("theme_save", { config: snapshot });
    if (seq > savedSeq) savedSeq = seq;
    if (seq === saveSeq) themeError.value = "";
  } catch (e) {
    if (seq === saveSeq) themeError.value = `保存主题失败：${e}`;
  } finally {
    if (seq === saveSeq) themeSaving.value = false;
  }
}

function scheduleSave(): void {
  if (!themeReady.value) return;
  if (saveTimer) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => void saveNow(), 260);
}

async function loadImage(name: string, bytes?: number[] | null): Promise<void> {
  if (imageUrl.value) URL.revokeObjectURL(imageUrl.value);
  imageUrl.value = "";
  if (!name) {
    imageError.value = "";
    applyAppearance();
    return;
  }
  try {
    const data = bytes ?? (await invoke<number[] | null>("theme_image_bytes", { name }));
    if (!data || !data.length) {
      imageError.value = "背景图文件不存在，可重新导入或清除";
      applyAppearance();
      return;
    }
    const ext = name.split(".").pop()?.toLowerCase() || "png";
    const mime = ext === "png" ? "image/png" : ext === "webp" ? "image/webp" : "image/jpeg";
    imageUrl.value = URL.createObjectURL(new Blob([new Uint8Array(data)], { type: mime }));
    imageError.value = "";
  } catch (e) {
    imageError.value = `读取背景图失败：${e}`;
  }
  applyAppearance();
}

async function applyThemeData(data: ThemeData): Promise<void> {
  themeReady.value = false;
  Object.assign(config, data.config);
  config.dark = { ...data.config.dark };
  config.light = { ...data.config.light };
  themeDir.value = data.dir;
  themeExists.value = data.exists;
  await loadImage(data.config.image, data.image);
  applyAppearance();
  themeReady.value = true;
}

async function loadTheme(): Promise<void> {
  try {
    await applyThemeData(await invoke<ThemeData>("theme_load"));
    themeError.value = "";
  } catch (e) {
    themeError.value = `读取主题失败：${e}`;
    themeReady.value = true;
    applyAppearance();
  }
}

async function pickBackground(): Promise<void> {
  imageError.value = "";
  imageBusy.value = true;
  try {
    const picked = await open({
      multiple: false,
      directory: false,
      filters: [{ name: "图片", extensions: ["png", "jpg", "jpeg", "webp"] }],
    });
    if (typeof picked !== "string" || !picked) return;
    const name = await invoke<string>("theme_import_image", { path: picked });
    config.image = name;
    await loadImage(name);
    await saveNow();
  } catch (e) {
    imageError.value = String(e);
  } finally {
    imageBusy.value = false;
  }
}

async function clearBackground(): Promise<void> {
  imageError.value = "";
  try {
    await invoke("theme_clear_image");
  } catch {
    /* 文件删不掉不影响把配置清空 */
  }
  config.image = "";
  if (imageUrl.value) URL.revokeObjectURL(imageUrl.value);
  imageUrl.value = "";
  applyAppearance();
  await saveNow();
}

/**
 * 把当前主题保存成一份独立主题包：先落盘，再让用户选择目标文件夹。
 * 目标文件夹必须为空（没有 theme.toml），避免覆盖别人的主题。
 */
async function saveAsTheme(): Promise<string | null> {
  await saveNow();
  const picked = await open({
    directory: true,
    multiple: false,
    title: "选择保存主题的位置",
  });
  if (typeof picked !== "string" || !picked) return null;
  try {
    return await invoke<string>("theme_export", { dir: picked, overwrite: false });
  } catch (e) {
    if (!String(e).includes("EXISTS")) throw e;
    try {
      await ElMessageBox.confirm(
        "这个文件夹里已经有一份主题（theme.toml），覆盖后无法撤销。",
        "覆盖已有主题？",
        {
          confirmButtonText: "覆盖",
          cancelButtonText: "取消",
          type: "warning",
        },
      );
    } catch {
      return null;
    }
    return invoke<string>("theme_export", { dir: picked, overwrite: true });
  }
}

async function openThemeDir(): Promise<void> {
  try {
    await invoke("theme_open_dir");
  } catch (e) {
    themeError.value = String(e);
  }
}

function setImageFit(fit: ThemeConfig["imageFit"]): void {
  config.imageFit = fit;
  applyAppearance();
}

function setImagePosition(axis: "x" | "y", value: number): void {
  if (axis === "x") config.imageX = Math.max(0, Math.min(100, Math.round(value)));
  else config.imageY = Math.max(0, Math.min(100, Math.round(value)));
  applyAppearance();
}

watch(theme, applyAppearance);
watch(
  config,
  () => {
    applyAppearance();
    scheduleSave();
  },
  { deep: true },
);
watch(settingsReady, (ready) => {
  if (ready) applyAppearance();
});

void loadTheme();

export function useAppearance() {
  return {
    config,
    currentPalette,
    seedColor,
    themeDir,
    themeFilePath,
    themeExists,
    themeReady,
    themeError,
    themeSaving,
    imageUrl,
    imageName,
    imageError,
    imageBusy,
    hasImage,
    setSeed,
    setMode,
    setAlgorithm,
    setColor,
    resetMode,
    resetColors,
    resetAll,
    pickBackground,
    clearBackground,
    saveAsTheme,
    openThemeDir,
    setImageFit,
    setImagePosition,
    applyAppearance,
    saveNow,
  };
}
