// Public Gvaste Pages engine bridge.
//
// `render.mjs` remains the v1 compatibility implementation while this module
// makes the semantic section registry authoritative for composition. Both
// Astro and Studio consume this module so new sections do not create a second
// renderer path.
import registry from "./section-registry.json" with { type: "json" };
import {
  detectLang,
  fileNameFor,
  highlightLines,
  langLabel,
} from "./js/modules/highlight.mjs";
import { prepareProfile } from "./profile/prepare.mjs";
// Consumer sections for the MINILOUD page (registry entries marked "consumer": "miniloud").
import { MINILOUD_PREPARERS, decorateView } from "./miniloud/prepare.mjs";
import * as legacy from "./render.mjs";
import { SCHEMA, V1_NAV_LABELS, V1_PRESET_IDS, V1_PRESETS, V1_SECTION_IDS } from "./v1-contract.mjs";

const CATALOG = registry.sections ?? {};
const PRESETS = V1_PRESETS;

function fail(message) {
  throw new Error(`[gvaste-pages] ${message}`);
}

function implementedVariants(id) {
  return new Set(CATALOG[id]?.implementedVariants ?? []);
}

function requireImplementedVariant(id, value) {
  const variant = String(value ?? "").trim().toLowerCase();
  if (implementedVariants(id).has(variant)) return variant;
  if (CATALOG[id]?.variants?.includes(variant)) {
    fail(`${id}.${variant} is registered but not implemented yet`);
  }
  fail(`Unknown ${id} variant "${variant}"`);
}

function escapeHtml(value) {
  return String(value ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function titleHtml(value) {
  return escapeHtml(value)
    .replaceAll("\r\n", "\n")
    .replaceAll("\\n", "\n")
    .split("\n")
    .map((line) => line.replaceAll(/\s+/g, " ").trim())
    .filter(Boolean)
    .join("<br>");
}

function sectionList(raw) {
  const preset = String(raw?.preset ?? "library");
  const presetSections = PRESETS[preset];
  if (!Array.isArray(presetSections)) fail(`Unknown preset "${preset}"`);
  const sections = Array.isArray(raw?.sections) ? raw.sections.map(String) : [...presetSections];
  if (!sections.length) fail("sections must list at least one section");
  const seen = new Set();
  for (const id of sections) {
    if (!CATALOG[id]) fail(`Unknown section "${id}"`);
    if (seen.has(id)) fail(`Duplicate section "${id}" is not supported by gvaste-pages/v1`);
    seen.add(id);
  }
  return sections;
}

function imageItem(item, path) {
  if (!item || typeof item !== "object" || Array.isArray(item)) fail(`${path} must be an image mapping`);
  const src = String(item.src ?? "").trim();
  const alt = String(item.alt ?? "").trim();
  if (!src) fail(`${path}.src is required`);
  if (!alt) fail(`${path}.alt is required`);
  const href = String(item.href ?? "").trim();
  return {
    ...item,
    src,
    alt,
    href,
    linked: Boolean(href),
    plain: !href,
  };
}

function codeEntry(item, path) {
  const raw = typeof item === "string" ? { code: item } : item;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) fail(`${path} must be a code mapping`);
  const source = String(raw.code ?? "").replace(/\r\n/g, "\n").replace(/\n$/, "");
  if (!source.trim()) fail(`${path}.code is required`);
  const lang = detectLang(source, raw.lang, raw.file);
  return {
    ...raw,
    code: source,
    lang,
    langLabel: langLabel(lang),
    file: fileNameFor({ ...raw, lang }),
    highlighted: highlightLines(source, lang),
  };
}

function aboutCapability(item, path, variant) {
  if (!item || typeof item !== "object" || Array.isArray(item)) fail(`${path} must be a capability mapping`);
  const title = String(item.title ?? "").trim();
  const body = String(item.body ?? "").trim();
  if (!title) fail(`${path}.title is required`);
  if (!body) fail(`${path}.body is required`);
  const image = item.image ? imageItem(item.image, `${path}.image`) : undefined;
  const result = item.result ? imageItem(item.result, `${path}.result`) : undefined;
  const code = item.code ? codeEntry(item.code, `${path}.code`) : undefined;
  const fact = String(item.fact ?? "").trim();

  if (variant === "visual-cards" && !image) fail(`${path}.image is required for about.visual-cards`);
  if (variant === "alternating-feature" && !image && !result) {
    fail(`${path} needs image or result evidence for about.alternating-feature`);
  }
  if (variant === "code-backed" && !code) fail(`${path}.code is required for about.code-backed`);
  if (variant === "result-backed" && !result) fail(`${path}.result is required for about.result-backed`);

  return { ...item, title, body, image, result, code, fact };
}

function prepareAbout(block, legacyAbout) {
  const requested = block?.variant;
  if (requested == null || String(requested).trim() === "") return legacyAbout;
  if (!block || typeof block !== "object" || Array.isArray(block)) fail("about must be a mapping");
  const variant = requireImplementedVariant("about", requested);
  const title = String(block.title ?? "").trim();
  if (!title) fail("about.title is required");
  const sourceItems = Array.isArray(block.capabilities)
    ? block.capabilities
    : Array.isArray(block.features)
      ? block.features
      : [];
  if (sourceItems.length < 2 || sourceItems.length > 5) {
    fail("semantic about needs 2 to 5 capabilities");
  }
  const capabilities = sourceItems.map((item, index) =>
    aboutCapability(item, `about.capabilities[${index}]`, variant),
  );
  return {
    ...block,
    title,
    titleHtml: titleHtml(title),
    variant,
    isSemantic: true,
    capabilities,
    capabilityCount: capabilities.length,
    hasFeatures: false,
    hasSteps: false,
    hasNotes: false,
  };
}

function preparePreview(block, project) {
  if (!block) fail("preview is required when the preview section is selected");
  if (typeof block !== "object" || Array.isArray(block)) fail("preview must be a mapping");
  const sourceImages = Array.isArray(block.images)
    ? block.images
    : Array.isArray(block.items)
      ? block.items
      : block.image
        ? [block.image]
        : [];
  if (!sourceImages.length) fail("preview needs image, images, or items");
  const images = sourceImages.map((item, index) => imageItem(item, `preview.images[${index}]`));
  const inferred = images.length > 1 ? "gallery" : "single";
  const variant = requireImplementedVariant("preview", block.variant ?? inferred);
  const primary = images[0];
  const annotations = Array.isArray(block.annotations)
    ? block.annotations.map((item, index) => {
        const path = `preview.annotations[${index}]`;
        if (!item || typeof item !== "object" || Array.isArray(item)) fail(`${path} must be a mapping`);
        const label = String(item.label ?? "").trim();
        if (!label) fail(`${path}.label is required`);
        const x = Number(item.x);
        const y = Number(item.y);
        if (!Number.isFinite(x) || x < 0 || x > 100) fail(`${path}.x must be 0 to 100`);
        if (!Number.isFinite(y) || y < 0 || y > 100) fail(`${path}.y must be 0 to 100`);
        return { label, x, y };
      })
    : [];
  if (variant === "annotated") {
    if (annotations.length < 2 || annotations.length > 6) fail("preview.annotated needs 2 to 6 annotations");
  }
  return {
    ...block,
    title: block.title || "Preview",
    titleHtml: titleHtml(block.title || "Preview"),
    variant,
    images,
    primary,
    annotations,
    hasHeader: true,
    hasCarousel: variant === "carousel" && images.length > 1,
    hasBar: variant === "carousel" && images.length > 1,
    hasGrid: variant === "gallery" || variant === "result-grid",
    hasSingle:
      variant === "single" ||
      variant === "window" ||
      variant === "device" ||
      (variant === "carousel" && images.length === 1),
    hasAnnotated: variant === "annotated",
    isWindow: variant === "window",
    isDevice: variant === "device",
    carouselLabel: `${project?.name ?? "Project"} preview`,
    captionInitial: primary?.caption ?? "",
    glowSrc: primary?.src ?? "",
  };
}

function withTabChrome(items, prefix) {
  return items.map((item, index) => ({
    ...item,
    n: index + 1,
    first: index === 0,
    tabId: `${prefix}-tab-${index}`,
    panelId: `${prefix}-panel-${index}`,
    selected: index === 0 ? "true" : "false",
    tabIndex: index === 0 ? "0" : "-1",
    hidden: index !== 0,
  }));
}

function playgroundScenario(item, path) {
  if (!item || typeof item !== "object" || Array.isArray(item)) fail(`${path} must be a scenario mapping`);
  const title = String(item.title ?? "").trim();
  const body = String(item.body ?? "").trim();
  if (!title) fail(`${path}.title is required`);
  if (!body) fail(`${path}.body is required`);
  const imageSource = item.image ?? item.result;
  if (!imageSource) fail(`${path}.image is required for playground.scenario`);
  return {
    ...item,
    title,
    body,
    note: String(item.note ?? "").trim(),
    image: imageItem(imageSource, `${path}.image`),
  };
}

function preparePlayground(block) {
  if (!block) fail("playground is required when the playground section is selected");
  if (typeof block !== "object" || Array.isArray(block)) fail("playground must be a mapping");
  const variant = requireImplementedVariant("playground", block.variant ?? "scenario");
  const executionSource = String(block.executionSource ?? "kit-native").trim().toLowerCase();
  const allowedSources = CATALOG.playground?.executionSources ?? [];
  if (!allowedSources.includes(executionSource)) {
    fail(`playground execution source "${executionSource}" is not allowed`);
  }
  const network = String(block.network ?? "none").trim().toLowerCase();
  const allowedNetwork = CATALOG.playground?.networkPolicies ?? [];
  if (!allowedNetwork.includes(network)) fail(`playground network policy "${network}" is not allowed`);
  if (variant === "scenario" && executionSource !== "kit-native") {
    fail("playground.scenario requires executionSource: kit-native");
  }
  const sourceItems = Array.isArray(block.scenarios)
    ? block.scenarios
    : Array.isArray(block.items)
      ? block.items
      : [];
  if (variant === "scenario" && (sourceItems.length < 2 || sourceItems.length > 6)) {
    fail("playground.scenario requires 2 to 6 maintained scenarios");
  }
  const scenarios = withTabChrome(
    sourceItems.map((item, index) => playgroundScenario(item, `playground.scenarios[${index}]`)),
    "playground",
  );
  return {
    ...block,
    title: block.title || "Playground",
    titleHtml: titleHtml(block.title || "Playground"),
    variant,
    executionSource,
    network,
    scenarios,
    isScenario: variant === "scenario",
  };
}

function terminalEntry(item, path) {
  const raw = typeof item === "string" ? { command: item } : item;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) fail(`${path} must be a command mapping`);
  const command = String(raw.command ?? "").trim();
  if (!command) fail(`${path}.command is required`);
  const output = raw.output == null ? "" : String(raw.output).replace(/\r\n/g, "\n").replace(/\n$/, "");
  return {
    ...raw,
    command,
    output,
    hasOutput: Boolean(output),
    hasMeta: Boolean(raw.label || raw.note),
  };
}

function prepareTerminal(block) {
  if (!block) fail("terminal is required when the terminal section is selected");
  if (typeof block !== "object" || Array.isArray(block)) fail("terminal must be a mapping");
  const sourceItems = Array.isArray(block.items)
    ? block.items
    : block.command
      ? [{ command: block.command, output: block.output, label: block.label, note: block.note }]
      : [];
  if (!sourceItems.length) fail("terminal needs command or items");
  const items = sourceItems.map((item, index) => ({
    ...terminalEntry(item, `terminal.items[${index}]`),
    n: index + 1,
    first: index === 0,
  }));
  const inferred = items.length > 1 ? "task-list" : items[0].hasOutput ? "session" : "command";
  const variant = requireImplementedVariant("terminal", block.variant ?? inferred);
  if (variant === "tabs" && items.length < 2) fail("terminal.tabs requires at least two items");
  const tabbed = withTabChrome(items, "terminal").map((item) => ({
    ...item,
    label: String(item.label ?? item.command).trim() || `Command ${item.n}`,
  }));
  return {
    ...block,
    title: block.title || "Terminal",
    titleHtml: titleHtml(block.title || "Terminal"),
    variant,
    items: variant === "tabs" ? tabbed : items,
    hasHeader: true,
    isSteps: variant === "steps",
    isSession: variant === "session",
    isTaskList: variant === "task-list",
    isTabs: variant === "tabs",
    hasList: variant !== "tabs",
  };
}

function prepareCode(block) {
  if (!block) fail("code is required when the code section is selected");
  if (typeof block !== "object" || Array.isArray(block)) fail("code must be a mapping");
  const sourceItems = Array.isArray(block.items)
    ? block.items
    : block.code
      ? [{ code: block.code, lang: block.lang, file: block.file, note: block.note, title: block.label }]
      : [];
  if (!sourceItems.length) fail("code needs code or items");
  const items = sourceItems.map((item, index) => ({
    ...codeEntry(item, `code.items[${index}]`),
    n: index + 1,
    first: index === 0,
  }));
  const resultSource = block.result?.image ?? block.result ?? block.image;
  const result = resultSource ? imageItem(resultSource, "code.result") : undefined;
  const inferred = items.length > 1 ? "steps" : result ? "split" : "snippet";
  const variant = requireImplementedVariant("code", block.variant ?? inferred);
  if (variant === "split" && !result) fail("code.split requires result or image evidence");
  if (variant === "steps" && items.length < 2) fail("code.steps requires at least two items");
  if (variant === "tabs" && items.length < 2) fail("code.tabs requires at least two items");
  const tabbed = withTabChrome(items, "code").map((item) => ({
    ...item,
    label: String(item.title ?? item.file ?? item.langLabel).trim() || `Example ${item.n}`,
  }));
  return {
    ...block,
    title: block.title || "Code",
    titleHtml: titleHtml(block.title || "Code"),
    variant,
    items: variant === "tabs" ? tabbed : items,
    primary: items[0],
    result,
    hasSingle: variant !== "steps" && variant !== "tabs",
    hasSteps: variant === "steps",
    hasTabs: variant === "tabs",
    hasResult: variant === "split" && Boolean(result),
  };
}

function comparisonSide(value, path, fallbackLabel) {
  if (!value || typeof value !== "object" || Array.isArray(value)) fail(`${path} is required`);
  const imageSource = value.image ?? (value.src ? value : undefined);
  if (!imageSource) fail(`${path}.image is required`);
  return {
    ...value,
    label: String(value.label ?? fallbackLabel),
    config: value.config == null ? "" : String(value.config).replace(/\r\n/g, "\n").replace(/\n$/, ""),
    image: imageItem(imageSource, `${path}.image`),
  };
}

function prepareComparison(block) {
  if (!block) fail("comparison is required when the comparison section is selected");
  if (typeof block !== "object" || Array.isArray(block)) fail("comparison must be a mapping");
  const variant = requireImplementedVariant("comparison", block.variant ?? "before-after");
  const items = Array.isArray(block.items) ? block.items : [];
  const leftRaw = block.left ?? block.before ?? items[0];
  const rightRaw = block.right ?? block.after ?? items[1];
  const leftLabel = variant === "before-after" || variant === "slider" ? "Before" : "A";
  const rightLabel = variant === "before-after" || variant === "slider" ? "After" : "B";
  const left = comparisonSide(leftRaw, "comparison.left", leftLabel);
  const right = comparisonSide(rightRaw, "comparison.right", rightLabel);
  const provenance = block.provenance && typeof block.provenance === "object" && !Array.isArray(block.provenance)
    ? { ...block.provenance }
    : {};
  if ((variant === "before-after" || variant === "configuration" || variant === "slider") && provenance.sameInput !== true) {
    fail(`comparison.${variant} requires provenance.sameInput: true`);
  }
  if (variant === "configuration" && (!left.config || !right.config)) {
    fail("comparison.configuration requires config on both sides");
  }
  if (provenance.source) {
    if (!provenance.source.label || !provenance.source.href) {
      fail("comparison.provenance.source requires label and href");
    }
  }
  return {
    ...block,
    title: block.title || "Comparison",
    titleHtml: titleHtml(block.title || "Comparison"),
    variant,
    left,
    right,
    provenance,
    hasSlider: variant === "slider",
    hasPair: variant !== "slider",
  };
}

function setupItem(item, path) {
  if (!item || typeof item !== "object" || Array.isArray(item)) fail(`${path} must be a setup item mapping`);
  const title = String(item.title ?? "").trim();
  if (!title) fail(`${path}.title is required`);
  const body = String(item.body ?? item.note ?? "").trim();
  const value = String(item.value ?? "").trim();
  const command = String(item.command ?? "").trim();
  if (!body && !value && !command) fail(`${path} needs body, value, or command evidence`);
  return { ...item, title, body, value, command };
}

function setupConfig(value) {
  if (value == null) return undefined;
  const raw = typeof value === "string" ? { code: value, lang: "yaml", file: "config.yaml" } : value;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) fail("setup.config must be text or a mapping");
  const code = String(raw.code ?? "").replace(/\r\n/g, "\n").replace(/\n$/, "");
  if (!code.trim()) fail("setup.config.code is required");
  const lang = detectLang(code, raw.lang, raw.file);
  return {
    ...raw,
    code,
    lang,
    langLabel: langLabel(lang),
    file: fileNameFor({ ...raw, lang }),
    highlighted: highlightLines(code, lang),
  };
}

function prepareSetup(block) {
  if (!block) fail("setup is required when the setup section is selected");
  if (typeof block !== "object" || Array.isArray(block)) fail("setup must be a mapping");
  const variant = requireImplementedVariant("setup", block.variant ?? "steps");
  const items = Array.isArray(block.items)
    ? block.items.map((item, index) => ({
        ...setupItem(item, `setup.items[${index}]`),
        n: index + 1,
      }))
    : [];
  const config = setupConfig(block.config);
  const verification = String(block.verification ?? "").trim();
  const notes = Array.isArray(block.notes)
    ? block.notes.map((item, index) => {
        const path = `setup.notes[${index}]`;
        if (!item || typeof item !== "object" || Array.isArray(item)) fail(`${path} must be a mapping`);
        const title = String(item.title ?? "").trim();
        const body = String(item.body ?? "").trim();
        if (!title) fail(`${path}.title is required`);
        if (!body) fail(`${path}.body is required`);
        return { title, body };
      })
    : [];

  if (variant === "steps" && items.length < 2) fail("setup.steps requires at least two items");
  if (variant === "config" && !config) fail("setup.config requires config evidence");
  if ((variant === "accounts" || variant === "environment") && items.length < 1) {
    fail(`setup.${variant} requires at least one item`);
  }
  if (variant === "first-run") {
    if (items.length < 1) fail("setup.first-run requires at least one item");
    if (!verification) fail("setup.first-run requires a verification signal");
  }

  return {
    ...block,
    title: block.title || "Setup",
    titleHtml: titleHtml(block.title || "Setup"),
    variant,
    items,
    itemCount: items.length,
    config,
    verification,
    notes,
    hasItems: items.length > 0,
    hasConfig: Boolean(config),
    hasNotes: notes.length > 0,
  };
}

const SEMANTIC_PREPARERS = {
  about: (raw, view) => prepareAbout(raw.about, view.about),
  preview: (raw, view) => preparePreview(raw.preview, view.project),
  playground: (raw) => preparePlayground(raw.playground),
  terminal: (raw) => prepareTerminal(raw.terminal),
  code: (raw) => prepareCode(raw.code),
  comparison: (raw) => prepareComparison(raw.comparison),
  setup: (raw) => prepareSetup(raw.setup),
  profile: (raw) => {
    const requested = String(raw?.profile?.variant ?? "standard").trim().toLowerCase();
    const variant = requested === "default" || requested === "" ? "standard" : requested;
    requireImplementedVariant("profile", variant);
    return prepareProfile({ ...raw.profile, variant }, { contentRoot: legacy.getContentRoot?.() });
  },
  ...MINILOUD_PREPARERS,
};

function hasSemanticOverride(id, raw) {
  if (id === "profile") return true;
  return id === "about" && raw?.about?.variant != null && String(raw.about.variant).trim() !== "";
}

function navFor(sections) {
  return sections
    .map((id) => ({ id, label: CATALOG[id]?.navLabel }))
    .filter((item) => item.label)
    .map((item) => ({ label: item.label, href: `#${item.id}`, anchor: true }));
}

function prepareWith(raw, legacyPrepare) {
  const sections = sectionList(raw);
  for (const id of sections) {
    const section = CATALOG[id];
    if (section.v1 && !hasSemanticOverride(id, raw)) continue;
    if (!SEMANTIC_PREPARERS[id]) {
      fail(`Section "${id}" is registered but not implemented by the semantic engine yet`);
    }
  }

  const bridgeSections = sections.filter(
    (id) => CATALOG[id]?.v1 === true && !hasSemanticOverride(id, raw),
  );
  const bridgeRaw = { ...raw, sections: bridgeSections };
  for (const id of sections) {
    if (hasSemanticOverride(id, raw)) delete bridgeRaw[id];
  }
  const view = legacyPrepare(bridgeRaw);
  const semantic = {};
  for (const id of sections) {
    const prepare = SEMANTIC_PREPARERS[id];
    if (prepare) semantic[id] = prepare(raw, view);
  }
  return decorateView({
    ...view,
    ...semantic,
    sections,
    nav: navFor(sections),
  }, raw);
}

export function prepareView(raw) {
  return prepareWith(raw, legacy.prepareView);
}

export function prepareSiteDocument(yamlPath, raw) {
  return prepareWith(raw, (bridgeRaw) => legacy.prepareSiteDocument(yamlPath, bridgeRaw));
}

export function prepareSite(yamlPath) {
  const raw = legacy.loadYaml(yamlPath);
  return prepareSiteDocument(yamlPath, raw);
}

export function validate(raw) {
  prepareView(raw);
  return raw;
}

export const configureEngine = legacy.configureEngine;
export const faviconSvg = legacy.faviconSvg;
export const injectFooterHtml = legacy.injectFooterHtml;
export const loadYaml = legacy.loadYaml;
export const renderFooterHtml = legacy.renderFooterHtml;
export const renderHeaderHtml = legacy.renderHeaderHtml;
export const renderSectionHtml = legacy.renderSectionHtml;
export const commandsKeyboardHtml = legacy.commandsKeyboardHtml;
export const commandsKeyboardKind = legacy.commandsKeyboardKind;
export const commandsKeyboardLayout = legacy.commandsKeyboardLayout;
export const commandKeyIds = legacy.commandKeyIds;

export { registry as SECTION_REGISTRY };
export { SCHEMA, V1_NAV_LABELS, V1_PRESET_IDS, V1_PRESETS, V1_SECTION_IDS };
