// Runtime theme engine: dual Dark/Light color profiles per palette/theme/saved-palette,
// 36+10 curated fonts with lazy subset preview loader, 13 button palettes,
// 10 button shapes x 7 variants, deep layout/motion/background tokens, and safe branding.
(() => {
  const FONT_CATALOG = [
    // Modern Sans
    { name: 'Outfit', cat: 'sans', spec: 'Outfit:wght@400;500;600;700;800' },
    { name: 'Inter', cat: 'sans', spec: 'Inter:wght@400;500;600;700' },
    { name: 'Plus Jakarta Sans', cat: 'sans', spec: 'Plus+Jakarta+Sans:wght@400;500;600;700;800' },
    { name: 'Sora', cat: 'sans', spec: 'Sora:wght@400;500;600;700;800' },
    { name: 'DM Sans', cat: 'sans', spec: 'DM+Sans:wght@400;500;600;700' },
    { name: 'Manrope', cat: 'sans', spec: 'Manrope:wght@400;500;600;700;800' },
    { name: 'Urbanist', cat: 'sans', spec: 'Urbanist:wght@400;500;600;700;800' },
    { name: 'Figtree', cat: 'sans', spec: 'Figtree:wght@400;500;600;700;800' },
    { name: 'Rubik', cat: 'sans', spec: 'Rubik:wght@400;500;600;700' },
    { name: 'Poppins', cat: 'sans', spec: 'Poppins:wght@400;500;600;700' },
    { name: 'Montserrat', cat: 'sans', spec: 'Montserrat:wght@400;500;600;700;800' },
    { name: 'Raleway', cat: 'sans', spec: 'Raleway:wght@400;500;600;700;800' },
    { name: 'Lexend', cat: 'sans', spec: 'Lexend:wght@400;500;600;700' },
    { name: 'IBM Plex Sans', cat: 'sans', spec: 'IBM+Plex+Sans:wght@400;500;600;700' },
    { name: 'Work Sans', cat: 'sans', spec: 'Work+Sans:wght@400;500;600;700' },
    { name: 'Nunito', cat: 'sans', spec: 'Nunito:wght@400;500;600;700;800' },
    { name: 'System UI', cat: 'sans', spec: null },
    // Tech / Gaming / Display
    { name: 'Space Grotesk', cat: 'tech', spec: 'Space+Grotesk:wght@400;500;600;700' },
    { name: 'Chakra Petch', cat: 'tech', spec: 'Chakra+Petch:wght@400;500;600;700' },
    { name: 'Orbitron', cat: 'tech', spec: 'Orbitron:wght@500;600;700;800' },
    { name: 'Oxanium', cat: 'tech', spec: 'Oxanium:wght@400;500;600;700;800' },
    { name: 'Rajdhani', cat: 'tech', spec: 'Rajdhani:wght@500;600;700' },
    { name: 'Exo 2', cat: 'tech', spec: 'Exo+2:wght@400;500;600;700;800' },
    { name: 'Audiowide', cat: 'display', spec: 'Audiowide' },
    { name: 'Syne', cat: 'display', spec: 'Syne:wght@500;600;700;800' },
    { name: 'Unbounded', cat: 'display', spec: 'Unbounded:wght@500;600;700;800' },
    { name: 'Bricolage Grotesque', cat: 'display', spec: 'Bricolage+Grotesque:wght@500;600;700;800' },
    { name: 'Archivo', cat: 'display', spec: 'Archivo:wght@500;600;700;800' },
    { name: 'Teko', cat: 'display', spec: 'Teko:wght@500;600;700' },
    { name: 'Barlow Condensed', cat: 'display', spec: 'Barlow+Condensed:wght@500;600;700;800' },
    // Editorial / Grand-Strategy Serif
    { name: 'Playfair Display', cat: 'serif', spec: 'Playfair+Display:wght@500;600;700;800' },
    { name: 'Fraunces', cat: 'serif', spec: 'Fraunces:wght@500;600;700;800' },
    { name: 'Cinzel', cat: 'serif', spec: 'Cinzel:wght@500;600;700;800' },
    { name: 'Cormorant Garamond', cat: 'serif', spec: 'Cormorant+Garamond:wght@500;600;700' },
    { name: 'Newsreader', cat: 'serif', spec: 'Newsreader:wght@400;500;600;700' },
    { name: 'Merriweather', cat: 'serif', spec: 'Merriweather:wght@400;700' },
  ];

  const MONO_FONT_CATALOG = [
    { name: 'UI Monospace', cat: 'mono', spec: null },
    { name: 'JetBrains Mono', cat: 'mono', spec: 'JetBrains+Mono:wght@400;500;600;700' },
    { name: 'Fira Code', cat: 'mono', spec: 'Fira+Code:wght@400;500;600;700' },
    { name: 'IBM Plex Mono', cat: 'mono', spec: 'IBM+Plex+Mono:wght@400;500;600;700' },
    { name: 'Space Mono', cat: 'mono', spec: 'Space+Mono:wght@400;700' },
    { name: 'Source Code Pro', cat: 'mono', spec: 'Source+Code+Pro:wght@400;500;600;700' },
    { name: 'Roboto Mono', cat: 'mono', spec: 'Roboto+Mono:wght@400;500;600;700' },
    { name: 'Inconsolata', cat: 'mono', spec: 'Inconsolata:wght@400;500;600;700' },
    { name: 'Martian Mono', cat: 'mono', spec: 'Martian+Mono:wght@400;600;700' },
    { name: 'Victor Mono', cat: 'mono', spec: 'Victor+Mono:wght@400;600;700' },
  ];

  const FONT_LIST = FONT_CATALOG.map(f => f.name);
  const MONO_FONT_LIST = MONO_FONT_CATALOG.map(f => f.name);
  const GOOGLE_FONT_SPECS = Object.fromEntries(
    [...FONT_CATALOG, ...MONO_FONT_CATALOG].filter(f => f.spec).map(f => [f.name, f.spec])
  );

  const FONT_PAIRINGS = [
    { id: 'modern-glass', label: 'Modern Glass', heading: 'Outfit', body: 'Inter', mono: 'UI Monospace' },
    { id: 'tactical-hud', label: 'Tactical HUD', heading: 'Chakra Petch', body: 'IBM Plex Sans', mono: 'JetBrains Mono' },
    { id: 'sci-fi-command', label: 'Sci-Fi Command', heading: 'Orbitron', body: 'Exo 2', mono: 'Martian Mono' },
    { id: 'esports-sharp', label: 'Esports Sharp', heading: 'Oxanium', body: 'Manrope', mono: 'Fira Code' },
    { id: 'grand-strategy', label: 'Grand Strategy', heading: 'Cinzel', body: 'Newsreader', mono: 'IBM Plex Mono' },
    { id: 'editorial-clean', label: 'Editorial Clean', heading: 'Fraunces', body: 'Plus Jakarta Sans', mono: 'Source Code Pro' },
    { id: 'bold-kinetic', label: 'Bold Kinetic', heading: 'Unbounded', body: 'Space Grotesk', mono: 'Space Mono' },
  ];

  const BUTTON_SHAPES = [
    { id: 'pill', label: 'Pill' },
    { id: 'rounded', label: 'Rounded' },
    { id: 'squircle', label: 'Squircle' },
    { id: 'soft-square', label: 'Soft Square' },
    { id: 'square', label: 'Square' },
    { id: 'chamfer', label: 'Chamfer' },
    { id: 'notched', label: 'Notched' },
    { id: 'skew', label: 'Skew' },
    { id: 'leaf', label: 'Leaf' },
    { id: 'bracket', label: 'Bracket' },
  ];

  const BUTTON_VARIANTS = [
    { id: 'gradient', label: 'Gradient' },
    { id: 'solid', label: 'Solid' },
    { id: 'outline', label: 'Outline' },
    { id: 'soft', label: 'Soft' },
    { id: 'glass', label: 'Glass' },
    { id: 'neon', label: 'Neon' },
    { id: 'hard-shadow', label: 'Hard Shadow' },
  ];

  const GLOW_PRESETS = {
    none: { enabled: false, intensity: 0, spreadPx: 0, colorMode: 'accent', heroGlow: 0, cardHoverGlow: 0, buttonGlow: 0, navGlow: 0, shadowIntensity: 0.15 },
    subtle: { enabled: true, intensity: 0.55, spreadPx: 14, colorMode: 'accent', heroGlow: 0.45, cardHoverGlow: 0.2, buttonGlow: 0.25, navGlow: 0.2, shadowIntensity: 0.3 },
    glass: { enabled: true, intensity: 1.0, spreadPx: 24, colorMode: 'dual', heroGlow: 1.0, cardHoverGlow: 0.35, buttonGlow: 0.45, navGlow: 0.3, shadowIntensity: 0.45 },
    neon: { enabled: true, intensity: 1.45, spreadPx: 34, colorMode: 'dual', heroGlow: 1.35, cardHoverGlow: 0.75, buttonGlow: 0.95, navGlow: 0.7, shadowIntensity: 0.65 },
    radiant: { enabled: true, intensity: 1.8, spreadPx: 48, colorMode: 'dual', heroGlow: 1.75, cardHoverGlow: 1.0, buttonGlow: 1.2, navGlow: 0.9, shadowIntensity: 0.8 },
  };

  function makeColors(o) {
    return {
      bgColor: o.bg || o.bar,
      surfaceBar: o.bar,
      cardBg: o.card,
      cardBgHover: o.hover,
      modalBg: o.modal || o.bar,
      accentPrimary: o.a1,
      accentSecondary: o.a2,
      text: o.text,
      textMuted: o.muted,
      textDim: o.dim,
      btnPrimaryBg: o.b1 || o.a1,
      btnPrimaryBgEnd: o.b2 || o.a2,
      btnPrimaryText: o.bText,
      btnSecondaryBg: o.bSec || o.card,
      btnSecondaryText: o.bSecText || o.text,
      btnSecondaryBorder: o.bSecBorder || o.border || o.a1,
      borderColor: o.border || o.a1,
      borderOpacity: o.bOp ?? 0.16,
      green: o.green || '#34d399',
      red: o.red || '#f87171',
      gold: o.gold || '#fbbf24',
    };
  }

  // 14 Dual-Mode Curated Palettes (every palette has BOTH dark & light profiles)
  const PALETTES = [
    {
      id: 'mint-indigo', name: 'Mint Indigo', mood: 'dark',
      dark: makeColors({ bg: '#0b0d17', bar: '#0f1220', card: '#131728', hover: '#1a1f36', a1: '#74ebd5', a2: '#9face6', text: '#ececec', muted: '#a0a0a0', dim: '#666666', bText: '#0b0d17', bSec: '#161b2e', bSecBorder: '#2a3454', bOp: 0.16 }),
      light: makeColors({ bg: '#eef3f9', bar: '#ffffff', card: '#ffffff', hover: '#f1f5f9', a1: '#0f766e', a2: '#4f46e5', text: '#0f172a', muted: '#475569', dim: '#64748b', bText: '#ffffff', bSec: '#f1f5f9', bSecBorder: '#cbd5e1', border: '#0f172a', bOp: 0.14, green: '#15803d', red: '#b91c1c', gold: '#b45309' }),
    },
    {
      id: 'helios-gold', name: 'Helios Gold', mood: 'vibrant',
      dark: makeColors({ bg: '#100c06', bar: '#171209', card: '#1f180c', hover: '#2c2211', a1: '#fbbf24', a2: '#f97316', text: '#fef9ee', muted: '#cfc0a3', dim: '#8c7d61', bText: '#1c1202', bSec: '#261e10', bSecBorder: '#47391e', bOp: 0.22 }),
      light: makeColors({ bg: '#fbf6ea', bar: '#fffdf7', card: '#ffffff', hover: '#f5ecd6', a1: '#b45309', a2: '#ea580c', text: '#261a08', muted: '#6b573b', dim: '#8e7757', bText: '#ffffff', bSec: '#f5ecd6', bSecBorder: '#decba3', border: '#3d2c12', bOp: 0.15, green: '#15803d', red: '#b91c1c', gold: '#a16207' }),
    },
    {
      id: 'cyber-lime', name: 'Cyber Lime', mood: 'vibrant',
      dark: makeColors({ bg: '#070b08', bar: '#0a0f0c', card: '#0f1713', hover: '#16241d', a1: '#a3e635', a2: '#22d3ee', text: '#f0fdf4', muted: '#9cb5a5', dim: '#5e7869', bText: '#0a1404', bSec: '#14201a', bSecBorder: '#2a4236', bOp: 0.22 }),
      light: makeColors({ bg: '#f2f7ec', bar: '#ffffff', card: '#ffffff', hover: '#e8f2dc', a1: '#4d7c0f', a2: '#0e7490', text: '#14220a', muted: '#435834', dim: '#647956', bText: '#ffffff', bSec: '#ecf4e1', bSecBorder: '#c1d6a7', border: '#273d14', bOp: 0.15, green: '#15803d', red: '#b91c1c', gold: '#b45309' }),
    },
    {
      id: 'nordic-frost', name: 'Nordic Frost', mood: 'dark',
      dark: makeColors({ bg: '#171c26', bar: '#1e2430', card: '#242b38', hover: '#2e3748', a1: '#88c0d0', a2: '#81a1c1', text: '#eceff4', muted: '#b4bfd1', dim: '#7a889e', bText: '#1b222c', bSec: '#2b3445', bSecBorder: '#435066', border: '#88c0d0', bOp: 0.2 }),
      light: makeColors({ bg: '#eceff4', bar: '#f8fafc', card: '#ffffff', hover: '#e5e9f0', a1: '#2e6f85', a2: '#4c566a', text: '#2e3440', muted: '#4c566a', dim: '#6c778c', bText: '#ffffff', bSec: '#e5e9f0', bSecBorder: '#c5cedc', border: '#2e3440', bOp: 0.14, green: '#15803d', red: '#b91c1c', gold: '#a16207' }),
    },
    {
      id: 'catppuccin', name: 'Mocha / Latte', mood: 'dark',
      dark: makeColors({ bg: '#11111b', bar: '#181825', card: '#1e1e2e', hover: '#28283d', a1: '#cba6f7', a2: '#89b4fa', text: '#cdd6f4', muted: '#a6adc8', dim: '#6c7086', bText: '#11111b', bSec: '#252538', bSecBorder: '#404060', bOp: 0.2 }),
      light: makeColors({ bg: '#eff1f5', bar: '#ffffff', card: '#ffffff', hover: '#e6e9ef', a1: '#8839ef', a2: '#1e66f5', text: '#4c4f69', muted: '#6c6f85', dim: '#8c8fa1', bText: '#ffffff', bSec: '#e6e9ef', bSecBorder: '#bcc0cc', border: '#4c4f69', bOp: 0.14, green: '#15803d', red: '#d20f39', gold: '#df8e1d' }),
    },
    {
      id: 'crimson-ops', name: 'Crimson Ops', mood: 'tactical',
      dark: makeColors({ bg: '#0c0607', bar: '#120a0c', card: '#190f12', hover: '#26171b', a1: '#fb7185', a2: '#f97316', text: '#fff1f2', muted: '#c7a4aa', dim: '#806268', bText: '#2b060d', bSec: '#231418', bSecBorder: '#4a2931', bOp: 0.22 }),
      light: makeColors({ bg: '#fdf2f4', bar: '#ffffff', card: '#ffffff', hover: '#fce7eb', a1: '#be123c', a2: '#c2410c', text: '#2a0d14', muted: '#6b424b', dim: '#91646e', bText: '#ffffff', bSec: '#fce7eb', bSecBorder: '#eabec7', border: '#4c1622', bOp: 0.15, green: '#15803d', red: '#b91c1c', gold: '#b45309' }),
    },
    {
      id: 'tokyo-night', name: 'Tokyo Night / Day', mood: 'vibrant',
      dark: makeColors({ bg: '#0d0e17', bar: '#131421', card: '#1a1b2b', hover: '#24263b', a1: '#7aa2f7', a2: '#f7768e', text: '#c0caf5', muted: '#9aa5ce', dim: '#5e6688', bText: '#0f101a', bSec: '#212337', bSecBorder: '#3b3f61', bOp: 0.22 }),
      light: makeColors({ bg: '#e1e2e7', bar: '#f2f3f7', card: '#ffffff', hover: '#e4e6ee', a1: '#2e7de9', a2: '#d20065', text: '#1f2335', muted: '#565a6e', dim: '#75798f', bText: '#ffffff', bSec: '#e4e6ee', bSecBorder: '#c2c5d4', border: '#2f3549', bOp: 0.15, green: '#15803d', red: '#b91c1c', gold: '#b45309' }),
    },
    {
      id: 'deep-sea', name: 'Deep Sea', mood: 'tactical',
      dark: makeColors({ bg: '#050c14', bar: '#08131d', card: '#0d1d2b', hover: '#142c40', a1: '#38bdf8', a2: '#2dd4bf', text: '#e0f2fe', muted: '#92b4c9', dim: '#58788c', bText: '#041b29', bSec: '#122638', bSecBorder: '#244969', bOp: 0.2 }),
      light: makeColors({ bg: '#eef6fb', bar: '#ffffff', card: '#ffffff', hover: '#e2eff8', a1: '#0369a1', a2: '#0f766e', text: '#0b2536', muted: '#416075', dim: '#648296', bText: '#ffffff', bSec: '#e2eff8', bSecBorder: '#bad4e6', border: '#0c3552', bOp: 0.14, green: '#15803d', red: '#b91c1c', gold: '#b45309' }),
    },
    {
      id: 'amber-terminal', name: 'Amber CRT', mood: 'tactical',
      dark: makeColors({ bg: '#0c0904', bar: '#120f08', card: '#19150b', hover: '#261f11', a1: '#fbbf24', a2: '#f59e0b', text: '#fef3c7', muted: '#cbb88b', dim: '#857552', bText: '#1c1202', bSec: '#241d10', bSecBorder: '#47391d', bOp: 0.22 }),
      light: makeColors({ bg: '#f7f3e8', bar: '#fffcf4', card: '#ffffff', hover: '#efe6d0', a1: '#a16207', a2: '#d97706', text: '#241b09', muted: '#635334', dim: '#877553', bText: '#ffffff', bSec: '#efe6d0', bSecBorder: '#d6c59f', border: '#3d2f14', bOp: 0.15, green: '#15803d', red: '#b91c1c', gold: '#a16207' }),
    },
    {
      id: 'synthwave', name: 'Synthwave', mood: 'vibrant',
      dark: makeColors({ bg: '#0d0618', bar: '#140b24', card: '#1c1033', hover: '#281747', a1: '#f472b6', a2: '#38bdf8', text: '#fdf2f8', muted: '#c6a8d4', dim: '#806491', bText: '#1f0618', bSec: '#251542', bSecBorder: '#492b7d', bOp: 0.24 }),
      light: makeColors({ bg: '#f8effa', bar: '#ffffff', card: '#ffffff', hover: '#f2e4f7', a1: '#be185d', a2: '#0284c7', text: '#290f33', muted: '#6b4778', dim: '#8f699c', bText: '#ffffff', bSec: '#f2e4f7', bSecBorder: '#dfbce8', border: '#461b54', bOp: 0.15, green: '#15803d', red: '#b91c1c', gold: '#b45309' }),
    },
    {
      id: 'emerald-tactic', name: 'Forest Ops', mood: 'tactical',
      dark: makeColors({ bg: '#06100c', bar: '#0b1812', card: '#0f2018', hover: '#162d22', a1: '#34d399', a2: '#10b981', text: '#ecfdf5', muted: '#99b8aa', dim: '#628073', bText: '#052e16', bSec: '#152b21', bSecBorder: '#264d3b', bOp: 0.2 }),
      light: makeColors({ bg: '#edf7f2', bar: '#ffffff', card: '#ffffff', hover: '#e0f2e9', a1: '#047857', a2: '#0d9488', text: '#0a261a', muted: '#3b6150', dim: '#5d8271', bText: '#ffffff', bSec: '#e0f2e9', bSecBorder: '#b2d9c6', border: '#0e3d28', bOp: 0.14, green: '#15803d', red: '#b91c1c', gold: '#b45309' }),
    },
    {
      id: 'rose-pine', name: 'Rose Pine', mood: 'dark',
      dark: makeColors({ bg: '#191724', bar: '#1f1d2e', card: '#26233a', hover: '#302d47', a1: '#ebbcba', a2: '#c4a7e7', text: '#e0def4', muted: '#9e9ab8', dim: '#6e6a86', bText: '#191724', bSec: '#2d2942', bSecBorder: '#474266', bOp: 0.2 }),
      light: makeColors({ bg: '#faf4ed', bar: '#fffaf3', card: '#fffaf3', hover: '#f2e9e1', a1: '#b4637a', a2: '#907aa9', text: '#3e3a52', muted: '#696580', dim: '#8c88a1', bText: '#ffffff', bSec: '#f2e9e1', bSecBorder: '#dfdad9', border: '#575279', bOp: 0.15, green: '#286983', red: '#b4637a', gold: '#ea9d34' }),
    },
    {
      id: 'mono-contrast', name: 'Obsidian / Paper', mood: 'light',
      dark: makeColors({ bg: '#070708', bar: '#0c0c0f', card: '#111114', hover: '#1a1a20', a1: '#f4f4f5', a2: '#a1a1aa', text: '#f4f4f5', muted: '#a1a1aa', dim: '#71717a', bText: '#09090b', bSec: '#17171d', bSecBorder: '#34343e', border: '#ffffff', bOp: 0.14 }),
      light: makeColors({ bg: '#f4f4f5', bar: '#ffffff', card: '#ffffff', hover: '#ececee', a1: '#18181b', a2: '#52525b', text: '#09090b', muted: '#52525b', dim: '#71717a', bText: '#ffffff', bSec: '#f4f4f5', bSecBorder: '#d4d4d8', border: '#09090b', bOp: 0.14, green: '#15803d', red: '#b91c1c', gold: '#b45309' }),
    },
    {
      id: 'warm-parchment', name: 'Warm Sand', mood: 'light',
      dark: makeColors({ bg: '#16110b', bar: '#1f1810', card: '#281f15', hover: '#362a1d', a1: '#eab308', a2: '#d97706', text: '#faf3e3', muted: '#cbbda0', dim: '#8c7e62', bText: '#1c1204', bSec: '#302519', bSecBorder: '#52402b', bOp: 0.2 }),
      light: makeColors({ bg: '#f5efe2', bar: '#faf6ef', card: '#fffdf8', hover: '#f2eadc', a1: '#b45309', a2: '#c2410c', text: '#292117', muted: '#6b5c49', dim: '#8f7f6a', bText: '#ffffff', bSec: '#f2eadc', bSecBorder: '#d9cbb2', border: '#292117', bOp: 0.15, green: '#15803d', red: '#b91c1c', gold: '#a16207' }),
    },
  ];

  // 13 Dedicated Button Palettes (independent Dark & Light button tokens)
  const BUTTON_PALETTES = [
    { id: 'match-theme', label: 'Match Theme', dark: null, light: null },
    { id: 'mint-cyber', label: 'Mint Cyber', dark: { btnPrimaryBg: '#74ebd5', btnPrimaryBgEnd: '#9face6', btnPrimaryText: '#0b0d17', btnSecondaryBg: '#162030', btnSecondaryText: '#e6faf6', btnSecondaryBorder: '#2e575a' }, light: { btnPrimaryBg: '#0f766e', btnPrimaryBgEnd: '#0284c7', btnPrimaryText: '#ffffff', btnSecondaryBg: '#e6f5f3', btnSecondaryText: '#0f3d39', btnSecondaryBorder: '#99d5ce' } },
    { id: 'helios-gold', label: 'Helios Gold', dark: { btnPrimaryBg: '#fbbf24', btnPrimaryBgEnd: '#f97316', btnPrimaryText: '#1c1002', btnSecondaryBg: '#261e10', btnSecondaryText: '#fef3c7', btnSecondaryBorder: '#5c461e' }, light: { btnPrimaryBg: '#b45309', btnPrimaryBgEnd: '#ea580c', btnPrimaryText: '#ffffff', btnSecondaryBg: '#fef3c7', btnSecondaryText: '#451a03', btnSecondaryBorder: '#fcd34d' } },
    { id: 'electric-violet', label: 'Electric Violet', dark: { btnPrimaryBg: '#c084fc', btnPrimaryBgEnd: '#818cf8', btnPrimaryText: '#140924', btnSecondaryBg: '#221a3b', btnSecondaryText: '#f3e8ff', btnSecondaryBorder: '#4c387a' }, light: { btnPrimaryBg: '#7c3aed', btnPrimaryBgEnd: '#4f46e5', btnPrimaryText: '#ffffff', btnSecondaryBg: '#f3e8ff', btnSecondaryText: '#3b0764', btnSecondaryBorder: '#d8b4fe' } },
    { id: 'crimson-strike', label: 'Crimson Strike', dark: { btnPrimaryBg: '#fb7185', btnPrimaryBgEnd: '#ef4444', btnPrimaryText: '#2b060d', btnSecondaryBg: '#2b1318', btnSecondaryText: '#ffe4e6', btnSecondaryBorder: '#6e2d3a' }, light: { btnPrimaryBg: '#be123c', btnPrimaryBgEnd: '#dc2626', btnPrimaryText: '#ffffff', btnSecondaryBg: '#ffe4e6', btnSecondaryText: '#4c0519', btnSecondaryBorder: '#fda4af' } },
    { id: 'ocean-pulse', label: 'Ocean Pulse', dark: { btnPrimaryBg: '#38bdf8', btnPrimaryBgEnd: '#2563eb', btnPrimaryText: '#081b2e', btnSecondaryBg: '#10243a', btnSecondaryText: '#e0f2fe', btnSecondaryBorder: '#28527a' }, light: { btnPrimaryBg: '#0369a1', btnPrimaryBgEnd: '#1d4ed8', btnPrimaryText: '#ffffff', btnSecondaryBg: '#e0f2fe', btnSecondaryText: '#0c4a6e', btnSecondaryBorder: '#7dd3fc' } },
    { id: 'emerald-surge', label: 'Emerald Surge', dark: { btnPrimaryBg: '#34d399', btnPrimaryBgEnd: '#059669', btnPrimaryText: '#052e16', btnSecondaryBg: '#10291e', btnSecondaryText: '#d1fae5', btnSecondaryBorder: '#266147' }, light: { btnPrimaryBg: '#047857', btnPrimaryBgEnd: '#0f766e', btnPrimaryText: '#ffffff', btnSecondaryBg: '#d1fae5', btnSecondaryText: '#064e3b', btnSecondaryBorder: '#6ee7b7' } },
    { id: 'hyper-lime', label: 'Hyper Lime', dark: { btnPrimaryBg: '#a3e635', btnPrimaryBgEnd: '#22c55e', btnPrimaryText: '#0c1a03', btnSecondaryBg: '#17260d', btnSecondaryText: '#ecfccb', btnSecondaryBorder: '#3c5e21' }, light: { btnPrimaryBg: '#4d7c0f', btnPrimaryBgEnd: '#15803d', btnPrimaryText: '#ffffff', btnSecondaryBg: '#ecfccb', btnSecondaryText: '#1a2e05', btnSecondaryBorder: '#bef264' } },
    { id: 'sunset-coral', label: 'Sunset Coral', dark: { btnPrimaryBg: '#fb923c', btnPrimaryBgEnd: '#f43f5e', btnPrimaryText: '#260b04', btnSecondaryBg: '#2b1915', btnSecondaryText: '#ffedd5', btnSecondaryBorder: '#6b3b30' }, light: { btnPrimaryBg: '#c2410c', btnPrimaryBgEnd: '#e11d48', btnPrimaryText: '#ffffff', btnSecondaryBg: '#ffedd5', btnSecondaryText: '#431407', btnSecondaryBorder: '#fdba74' } },
    { id: 'arctic-frost', label: 'Arctic Frost', dark: { btnPrimaryBg: '#e0f2fe', btnPrimaryBgEnd: '#93c5fd', btnPrimaryText: '#0f172a', btnSecondaryBg: '#1e293b', btnSecondaryText: '#f1f5f9', btnSecondaryBorder: '#475569' }, light: { btnPrimaryBg: '#1e293b', btnPrimaryBgEnd: '#334155', btnPrimaryText: '#f8fafc', btnSecondaryBg: '#f1f5f9', btnSecondaryText: '#0f172a', btnSecondaryBorder: '#cbd5e1' } },
    { id: 'stealth-mono', label: 'Stealth Mono', dark: { btnPrimaryBg: '#f4f4f5', btnPrimaryBgEnd: '#d4d4d8', btnPrimaryText: '#09090b', btnSecondaryBg: '#18181b', btnSecondaryText: '#fafafa', btnSecondaryBorder: '#3f3f46' }, light: { btnPrimaryBg: '#18181b', btnPrimaryBgEnd: '#3f3f46', btnPrimaryText: '#ffffff', btnSecondaryBg: '#f4f4f5', btnSecondaryText: '#18181b', btnSecondaryBorder: '#d4d4d8' } },
    { id: 'tactical-brass', label: 'Tactical Brass', dark: { btnPrimaryBg: '#d4a373', btnPrimaryBgEnd: '#a98467', btnPrimaryText: '#1a120b', btnSecondaryBg: '#261e16', btnSecondaryText: '#f5ebe0', btnSecondaryBorder: '#574636' }, light: { btnPrimaryBg: '#7f5539', btnPrimaryBgEnd: '#9c6644', btnPrimaryText: '#ffffff', btnSecondaryBg: '#f5ebe0', btnSecondaryText: '#3d2817', btnSecondaryBorder: '#ddb892' } },
    { id: 'neon-magenta', label: 'Neon Magenta', dark: { btnPrimaryBg: '#f472b6', btnPrimaryBgEnd: '#38bdf8', btnPrimaryText: '#1f0618', btnSecondaryBg: '#2a1230', btnSecondaryText: '#fce7f3', btnSecondaryBorder: '#6e2c7d' }, light: { btnPrimaryBg: '#be185d', btnPrimaryBgEnd: '#0284c7', btnPrimaryText: '#ffffff', btnSecondaryBg: '#fce7f3', btnSecondaryText: '#500724', btnSecondaryBorder: '#f9a8d4' } },
  ];

  // 14 Dual-Mode Curated Full Themes
  const PRESETS = PALETTES.map((pal, i) => {
    const extras = [
      { id: 'midnight-glass', label: 'Midnight Glass', desc: 'Signature mint-cyan & indigo glass', typography: { fontHeading: 'Outfit', fontBody: 'Inter', fontMono: 'UI Monospace' }, layout: { radius: 16, radiusSm: 8, buttonStyle: 'pill', buttonVariant: 'gradient', cardStyle: 'glass', navStyle: 'pills' }, glow: GLOW_PRESETS.glass },
      { id: 'helios-gold', label: 'Helios Gold', desc: 'Solar amber prestige & warm glass', typography: { fontHeading: 'Cinzel', fontBody: 'Plus Jakarta Sans', fontMono: 'IBM Plex Mono' }, layout: { radius: 12, radiusSm: 6, buttonStyle: 'chamfer', buttonVariant: 'gradient', cardStyle: 'tinted', navStyle: 'underline' }, glow: GLOW_PRESETS.subtle },
      { id: 'cyber-arcade', label: 'Cyber Arcade', desc: 'Bold lime-cyan neo-brutalist HUD', typography: { fontHeading: 'Syne', fontBody: 'Space Grotesk', fontMono: 'Space Mono' }, layout: { radius: 6, radiusSm: 4, buttonStyle: 'soft-square', buttonVariant: 'hard-shadow', cardStyle: 'brutalist', navStyle: 'boxed' }, glow: GLOW_PRESETS.subtle },
      { id: 'nordic-frost', label: 'Nordic Frost', desc: 'Cool slate blue & frosted glass', typography: { fontHeading: 'Plus Jakarta Sans', fontBody: 'Inter', fontMono: 'IBM Plex Mono' }, layout: { radius: 12, radiusSm: 8, buttonStyle: 'rounded', buttonVariant: 'glass', cardStyle: 'glass', navStyle: 'minimal' }, glow: GLOW_PRESETS.subtle },
      { id: 'royal-violet', label: 'Mocha / Latte', desc: 'Velvet pastel accents, dark & light', typography: { fontHeading: 'Sora', fontBody: 'Manrope', fontMono: 'Fira Code' }, layout: { radius: 16, radiusSm: 10, buttonStyle: 'squircle', buttonVariant: 'soft', cardStyle: 'elevated', navStyle: 'pills' }, glow: GLOW_PRESETS.glass },
      { id: 'crimson-command', label: 'Crimson Command', desc: 'High-stakes tactical war-room UI', typography: { fontHeading: 'Chakra Petch', fontBody: 'DM Sans', fontMono: 'Martian Mono' }, layout: { radius: 6, radiusSm: 3, buttonStyle: 'notched', buttonVariant: 'neon', cardStyle: 'outlined', navStyle: 'boxed' }, glow: GLOW_PRESETS.neon },
      { id: 'tokyo-neon', label: 'Tokyo Neon', desc: 'Electric blue & sakura cyber night', typography: { fontHeading: 'Oxanium', fontBody: 'Inter', fontMono: 'JetBrains Mono' }, layout: { radius: 12, radiusSm: 6, buttonStyle: 'skew', buttonVariant: 'gradient', cardStyle: 'glass', navStyle: 'underline' }, glow: GLOW_PRESETS.neon },
      { id: 'abyssal-command', label: 'Abyssal Command', desc: 'Deep oceanic navy with cyan radar', typography: { fontHeading: 'Orbitron', fontBody: 'Exo 2', fontMono: 'Fira Code' }, layout: { radius: 10, radiusSm: 6, buttonStyle: 'bracket', buttonVariant: 'outline', cardStyle: 'outlined', navStyle: 'underline' }, glow: GLOW_PRESETS.glass },
      { id: 'amber-crt', label: 'Amber Terminal', desc: 'Retro phosphor CRT command deck', typography: { fontHeading: 'Space Mono', fontBody: 'IBM Plex Sans', fontMono: 'Space Mono' }, layout: { radius: 4, radiusSm: 2, buttonStyle: 'square', buttonVariant: 'outline', cardStyle: 'flat', navStyle: 'boxed' }, glow: GLOW_PRESETS.subtle },
      { id: 'synthwave-pulse', label: 'Synthwave Pulse', desc: 'Magenta & electric sky retrowave', typography: { fontHeading: 'Audiowide', fontBody: 'Rubik', fontMono: 'Victor Mono' }, layout: { radius: 14, radiusSm: 8, buttonStyle: 'leaf', buttonVariant: 'gradient', cardStyle: 'tinted', navStyle: 'pills' }, glow: GLOW_PRESETS.radiant },
      { id: 'emerald-night', label: 'Emerald Night', desc: 'Tactical forest slate & mint-green', typography: { fontHeading: 'Chakra Petch', fontBody: 'IBM Plex Sans', fontMono: 'JetBrains Mono' }, layout: { radius: 8, radiusSm: 4, buttonStyle: 'chamfer', buttonVariant: 'soft', cardStyle: 'elevated', navStyle: 'pills' }, glow: GLOW_PRESETS.subtle },
      { id: 'rose-pine', label: 'Rose Pine', desc: 'Soft muted plum & warm dusk', typography: { fontHeading: 'Fraunces', fontBody: 'Figtree', fontMono: 'Source Code Pro' }, layout: { radius: 16, radiusSm: 10, buttonStyle: 'leaf', buttonVariant: 'soft', cardStyle: 'tinted', navStyle: 'minimal' }, glow: GLOW_PRESETS.subtle },
      { id: 'obsidian-mono', label: 'Obsidian / Paper', desc: 'Flat monochrome, razor-sharp contrast', typography: { fontHeading: 'IBM Plex Sans', fontBody: 'Inter', fontMono: 'IBM Plex Mono' }, layout: { radius: 4, radiusSm: 2, buttonStyle: 'square', buttonVariant: 'solid', cardStyle: 'flat', navStyle: 'underline' }, glow: GLOW_PRESETS.none },
      { id: 'warm-parchment', label: 'Warm Parchment', desc: 'Classic editorial sand & burnt amber', typography: { fontHeading: 'Playfair Display', fontBody: 'Newsreader', fontMono: 'IBM Plex Mono' }, layout: { radius: 14, radiusSm: 8, buttonStyle: 'pill', buttonVariant: 'solid', cardStyle: 'elevated', navStyle: 'minimal' }, glow: GLOW_PRESETS.none },
    ][i];
    return {
      id: extras.id,
      label: extras.label,
      desc: extras.desc,
      patch: {
        presetName: extras.id,
        colors: pal.dark,
        darkColors: pal.dark,
        lightColors: pal.light,
        typography: extras.typography,
        layout: extras.layout,
        glow: extras.glow,
      },
    };
  });

  const DEFAULT_CONFIG = {
    presetName: 'midnight-glass',
    colorScheme: 'dark',
    colors: PALETTES[0].dark,
    darkColors: PALETTES[0].dark,
    lightColors: PALETTES[0].light,
    glow: { ...GLOW_PRESETS.glass, customColor: '#74ebd5' },
    typography: {
      fontHeading: 'Outfit',
      fontBody: 'Inter',
      fontMono: 'UI Monospace',
      fontScale: 1.0,
      headingWeight: 700,
      headingTracking: -0.01,
      headingTransform: 'none',
      lineHeight: 1.55,
      monoRatings: false,
    },
    layout: {
      radius: 16,
      radiusSm: 8,
      buttonStyle: 'pill',
      buttonVariant: 'gradient',
      btnGradientAngle: 135,
      buttonSize: 'normal',
      buttonHoverEffect: 'lift',
      buttonBorderWidthPx: 1,
      buttonFontWeight: 600,
      buttonUppercase: false,
      cardStyle: 'glass',
      headerStyle: 'sticky',
      navStyle: 'pills',
      heroLayout: 'split',
      heroTitleStyle: 'gradient',
      density: 'comfortable',
      maxWidthPx: 1400,
      tableStriped: false,
      tableColDividers: true,
      tableHoverBar: false,
      showStatsStrip: true,
      showFeatureCards: true,
      showInsightsStrip: true,
      cardGlassOpacity: 1.0,
      cardBlurPx: 0,
      borderWidthPx: 1,
      showHeroEmblem: true,
      showHeroGlow: true,
      headerLogoHeightPx: 24,
      heroEmblemSizePx: 240,
      logoShape: 'original',
    },
    motion: {
      level: 'full',
      emblemAnimation: 'float',
      cardHoverLift: 'lift',
      rowAnimations: true,
    },
    background: {
      mode: 'shader',
      shaderPaletteMode: 'tod',
      shaderDarkBase: '#04091a',
      shaderDarkA: '#16316e',
      shaderDarkB: '#1e4280',
      shaderLightBase: '#3e4f7a',
      shaderLightA: '#6b85bf',
      shaderLightB: '#80a2c2',
      gradientAngle: 135,
      swirlStrength: 1.0,
      brightness: 1.0,
      todMode: 'auto',
      fixedHour: 0.0,
      timeScale: 1.0,
      pixelSize: 4.0,
      scanlines: 0.04,
      vignette: 0.85,
      geminifyEnabled: true,
    },
    branding: {
      heroSubtitle: "Community Human vs Nation leaderboard, clan/nation standings, and live match telemetry ingested from OpenFront.io's public API.",
      announcementEnabled: false,
      announcementText: '',
      announcementTone: 'info',
      announcementLink: '',
      announcementDismissible: true,
      footerNote: 'Live API Sync · HvN Elo (hvn-elo-v2.1)',
    },
    testing: {
      canaryBadge: false,
      allowVisitorThemes: false,
    },
    savedPalettes: [],
  };

  // ── Color & Dual-Mode Seed Generation ───────────────────────────
  function hexToRgb(hex) {
    const m = /^#([0-9a-f]{6})$/i.exec(String(hex || '').trim());
    if (!m) return [116, 235, 213];
    const n = parseInt(m[1], 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  }
  function rgbToHex(r, g, b) {
    const cl = v => Math.max(0, Math.min(255, Math.round(v)));
    return `#${[r, g, b].map(v => cl(v).toString(16).padStart(2, '0')).join('')}`;
  }
  function hexToHsl(hex) {
    let [r, g, b] = hexToRgb(hex).map(v => v / 255);
    const max = Math.max(r, g, b), min = Math.min(r, g, b);
    let h = 0, s = 0, l = (max + min) / 2;
    if (max !== min) {
      const d = max - min;
      s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
      if (max === r) h = (g - b) / d + (g < b ? 6 : 0);
      else if (max === g) h = (b - r) / d + 2;
      else h = (r - g) / d + 4;
      h /= 6;
    }
    return [h * 360, s * 100, l * 100];
  }
  function hslToHex(h, s, l) {
    h = ((h % 360) + 360) % 360;
    s = Math.max(0, Math.min(100, s)) / 100;
    l = Math.max(0, Math.min(100, l)) / 100;
    const c = (1 - Math.abs(2 * l - 1)) * s;
    const x = c * (1 - Math.abs((h / 60) % 2 - 1));
    const m = l - c / 2;
    let [r, g, b] = h < 60 ? [c, x, 0] : h < 120 ? [x, c, 0] : h < 180 ? [0, c, x] : h < 240 ? [0, x, c] : h < 300 ? [x, 0, c] : [c, 0, x];
    return rgbToHex((r + m) * 255, (g + m) * 255, (b + m) * 255);
  }
  function relLum(hex) {
    const ch = hexToRgb(hex).map(v => {
      const s = v / 255;
      return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    });
    return 0.2126 * ch[0] + 0.7152 * ch[1] + 0.0722 * ch[2];
  }
  function pickTextFor(bgHex) { return relLum(bgHex) > 0.34 ? '#0b0d17' : '#ffffff'; }

  function generateSingleModeFromSeed(seedHex, harmony, tone) {
    const [h, s] = hexToHsl(seedHex);
    const sat = Math.max(46, Math.min(92, s));
    const offset = harmony === 'complementary' ? 180 : harmony === 'triadic' ? 120 : harmony === 'mono' ? 0 : 34;
    const isLight = tone === 'light';
    const a1 = hslToHex(h, sat, isLight ? 36 : 68);
    const a2 = hslToHex(h + offset, harmony === 'mono' ? sat * 0.65 : sat * 0.9, isLight ? 42 : 74);
    const bText = pickTextFor(a1);
    if (isLight) {
      return makeColors({
        bg: hslToHex(h, 20, 95), bar: hslToHex(h, 18, 99), card: '#ffffff', hover: hslToHex(h, 24, 93), modal: '#ffffff',
        a1, a2, text: hslToHex(h, 28, 12), muted: hslToHex(h, 16, 36), dim: hslToHex(h, 12, 50),
        b1: a1, b2: a2, bText, bSec: hslToHex(h, 22, 93), bSecBorder: hslToHex(h, 18, 78), border: hslToHex(h, 26, 18), bOp: 0.14,
        green: '#15803d', red: '#b91c1c', gold: '#b45309',
      });
    }
    return makeColors({
      bg: hslToHex(h, 30, 6), bar: hslToHex(h, 28, 9), card: hslToHex(h, 26, 12), hover: hslToHex(h, 28, 17), modal: hslToHex(h, 28, 10),
      a1, a2, text: '#f1f5f9', muted: hslToHex(h, 14, 68), dim: hslToHex(h, 12, 46),
      b1: a1, b2: a2, bText, bSec: hslToHex(h, 26, 15), bSecBorder: hslToHex(h, 24, 28), border: a1, bOp: 0.2,
    });
  }

  function generateDualPaletteFromSeed(seedHex, harmony = 'analogous') {
    return {
      dark: generateSingleModeFromSeed(seedHex, harmony, 'dark'),
      light: generateSingleModeFromSeed(seedHex, harmony, 'light'),
    };
  }

  function deriveOppositePalette(sourceColors, targetScheme) {
    const src = sourceColors || PALETTES[0].dark;
    const [h1, s1] = hexToHsl(src.accentPrimary);
    const [h2, s2] = hexToHsl(src.accentSecondary);
    const isLight = targetScheme === 'light';
    const base = generateSingleModeFromSeed(src.accentPrimary, 'analogous', targetScheme);
    base.accentPrimary = hslToHex(h1, Math.max(40, Math.min(90, s1)), isLight ? 36 : 68);
    base.accentSecondary = hslToHex(h2, Math.max(36, Math.min(90, s2)), isLight ? 42 : 74);
    base.btnPrimaryBg = base.accentPrimary;
    base.btnPrimaryBgEnd = base.accentSecondary;
    base.btnPrimaryText = pickTextFor(base.btnPrimaryBg);
    return base;
  }

  function deepClone(obj) { return JSON.parse(JSON.stringify(obj)); }
  function mergeConfig(base, incoming) {
    const out = deepClone(base);
    if (!incoming || typeof incoming !== 'object') return out;
    for (const key of Object.keys(out)) {
      if (incoming[key] === undefined || incoming[key] === null) continue;
      if (Array.isArray(out[key])) {
        if (Array.isArray(incoming[key])) out[key] = deepClone(incoming[key]);
      } else if (typeof out[key] === 'object' && out[key] !== null && typeof incoming[key] === 'object') {
        out[key] = mergeConfig(out[key], incoming[key]);
      } else {
        out[key] = incoming[key];
      }
    }
    return out;
  }

  function isSafeLink(raw) {
    const s = String(raw || '').trim();
    if (!s) return true;
    if (s.startsWith('/') && !s.startsWith('//')) return true;
    if (s.startsWith('https://') && !/\s/.test(s)) return true;
    return false;
  }

  function sanitizePalette(raw, fallback) {
    const out = mergeConfig(fallback, raw || {});
    const validHex = v => /^#[0-9a-f]{6}$/i.test(String(v || '').trim());
    for (const k of Object.keys(fallback)) {
      if (k === 'borderOpacity') continue;
      out[k] = validHex(out[k]) ? out[k].toLowerCase() : fallback[k];
    }
    out.borderOpacity = Math.max(0.02, Math.min(0.85, Number(out.borderOpacity) || fallback.borderOpacity));
    return out;
  }

  function sanitizeConfig(raw) {
    const cfg = mergeConfig(DEFAULT_CONFIG, raw);
    if (!['dark', 'light', 'system'].includes(cfg.colorScheme)) cfg.colorScheme = 'dark';
    const legacy = raw && raw.colors ? raw.colors : null;
    cfg.darkColors = sanitizePalette((raw && raw.darkColors) || (cfg.colorScheme !== 'light' ? legacy : null), DEFAULT_CONFIG.darkColors);
    cfg.lightColors = sanitizePalette((raw && raw.lightColors) || (cfg.colorScheme === 'light' ? legacy : null), DEFAULT_CONFIG.lightColors);
    cfg.colors = cfg.colorScheme === 'light' ? deepClone(cfg.lightColors) : deepClone(cfg.darkColors);

    const validHex = v => /^#[0-9a-f]{6}$/i.test(String(v || '').trim());
    if (!validHex(cfg.glow.customColor)) cfg.glow.customColor = DEFAULT_CONFIG.glow.customColor;
    ['shaderDarkBase', 'shaderDarkA', 'shaderDarkB', 'shaderLightBase', 'shaderLightA', 'shaderLightB'].forEach(k => {
      if (!validHex(cfg.background[k])) cfg.background[k] = DEFAULT_CONFIG.background[k];
    });
    if (!FONT_LIST.includes(cfg.typography.fontHeading)) cfg.typography.fontHeading = 'Outfit';
    if (!FONT_LIST.includes(cfg.typography.fontBody)) cfg.typography.fontBody = 'Inter';
    if (!MONO_FONT_LIST.includes(cfg.typography.fontMono)) cfg.typography.fontMono = 'UI Monospace';
    if (!BUTTON_SHAPES.some(s => s.id === cfg.layout.buttonStyle)) cfg.layout.buttonStyle = 'pill';
    if (!BUTTON_VARIANTS.some(v => v.id === cfg.layout.buttonVariant)) cfg.layout.buttonVariant = 'gradient';
    if (!['compact', 'normal', 'large'].includes(cfg.layout.buttonSize)) cfg.layout.buttonSize = 'normal';
    if (!['lift', 'scale', 'glow', 'shine', 'press', 'none'].includes(cfg.layout.buttonHoverEffect)) cfg.layout.buttonHoverEffect = 'lift';
    if (!['flat', 'glass', 'elevated', 'outlined', 'tinted', 'brutalist'].includes(cfg.layout.cardStyle)) cfg.layout.cardStyle = 'glass';
    if (!['sticky', 'floating', 'static'].includes(cfg.layout.headerStyle)) cfg.layout.headerStyle = 'sticky';
    if (!['pills', 'underline', 'boxed', 'minimal'].includes(cfg.layout.navStyle)) cfg.layout.navStyle = 'pills';
    if (!['split', 'centered', 'compact'].includes(cfg.layout.heroLayout)) cfg.layout.heroLayout = 'split';
    if (!['gradient', 'solid', 'accent-gradient', 'glow'].includes(cfg.layout.heroTitleStyle)) cfg.layout.heroTitleStyle = 'gradient';
    if (!['compact', 'comfortable', 'spacious'].includes(cfg.layout.density)) cfg.layout.density = 'comfortable';
    if (!['original', 'rounded', 'circle'].includes(cfg.layout.logoShape)) cfg.layout.logoShape = 'original';
    if (!['full', 'reduced', 'none'].includes(cfg.motion.level)) cfg.motion.level = 'full';
    if (!['float', 'pulse', 'spin-slow', 'none'].includes(cfg.motion.emblemAnimation)) cfg.motion.emblemAnimation = 'float';
    if (!['none', 'subtle', 'lift', 'pop'].includes(cfg.motion.cardHoverLift)) cfg.motion.cardHoverLift = 'lift';
    if (!['shader', 'gradient', 'grid', 'solid'].includes(cfg.background.mode)) cfg.background.mode = 'shader';
    if (!['tod', 'theme', 'custom'].includes(cfg.background.shaderPaletteMode)) cfg.background.shaderPaletteMode = 'tod';
    if (!isSafeLink(cfg.branding.announcementLink)) cfg.branding.announcementLink = '';
    if (!Array.isArray(cfg.savedPalettes)) cfg.savedPalettes = [];
    cfg.savedPalettes = cfg.savedPalettes.slice(0, 12).map((p, idx) => ({
      id: p.id || `pal-${idx}`,
      name: p.name || `Saved ${idx + 1}`,
      colorScheme: p.colorScheme === 'light' ? 'light' : 'dark',
      dark: sanitizePalette(p.dark || (p.colorScheme !== 'light' ? p.colors : null), DEFAULT_CONFIG.darkColors),
      light: sanitizePalette(p.light || (p.colorScheme === 'light' ? p.colors : null), DEFAULT_CONFIG.lightColors),
      colors: sanitizePalette(p.colors || p.dark, DEFAULT_CONFIG.darkColors),
    }));
    return cfg;
  }

  function hexToRgba(hex, alpha) {
    const [r, g, b] = hexToRgb(hex);
    return `rgba(${r}, ${g}, ${b}, ${Math.max(0, Math.min(1, alpha)).toFixed(3)})`;
  }

  function resolveFontStack(name, kind) {
    if (kind === 'mono') {
      if (!name || name === 'UI Monospace') return 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace';
      return `'${name}', ui-monospace, SFMono-Regular, Menlo, monospace`;
    }
    if (!name || name === 'System UI') return "system-ui, -apple-system, 'Segoe UI', Roboto, sans-serif";
    return `'${name}', system-ui, -apple-system, sans-serif`;
  }

  let loadedFontKey = '';
  function syncGoogleFonts(typography) {
    const wanted = new Set();
    for (const fam of [typography.fontHeading, typography.fontBody, typography.fontMono]) {
      if (GOOGLE_FONT_SPECS[fam]) wanted.add(GOOGLE_FONT_SPECS[fam]);
    }
    const key = [...wanted].sort().join('|');
    if (key === loadedFontKey) return;
    loadedFontKey = key;
    let link = document.getElementById('hvn-dynamic-fonts');
    if (wanted.size === 0) {
      if (link) link.remove();
      return;
    }
    const href = `https://fonts.googleapis.com/css2?${[...wanted].sort().map(s => `family=${s}`).join('&')}&display=swap`;
    if (!link) {
      link = document.createElement('link');
      link.id = 'hvn-dynamic-fonts';
      link.rel = 'stylesheet';
      document.head.appendChild(link);
    }
    link.href = href;
  }

  // Lazy subsetted Google Fonts loader exclusively for the Admin Font Preview Browser.
  const loadedPreviewFamilies = new Set();
  function loadPreviewFontBatch(families) {
    const fresh = [...new Set(families)].filter(f => GOOGLE_FONT_SPECS[f] && !loadedPreviewFamilies.has(f));
    if (!fresh.length) return;
    fresh.forEach(f => loadedPreviewFamilies.add(f));
    const subsetText = encodeURIComponent('HvNEloAaBbCcDdEeFfGgHhIiJjKkLlMmNnOoPpQqRrSsTtUuVvWwXxYyZz0123456789 .,+-:·');
    // Chunk requests to keep URL length modest.
    for (let i = 0; i < fresh.length; i += 10) {
      const slice = fresh.slice(i, i + 10);
      const specs = slice.map(f => `family=${GOOGLE_FONT_SPECS[f]}`).join('&');
      const link = document.createElement('link');
      link.rel = 'stylesheet';
      link.href = `https://fonts.googleapis.com/css2?${specs}&text=${subsetText}&display=swap`;
      link.dataset.previewBatch = String(i);
      document.head.appendChild(link);
    }
  }

  let activeConfig = deepClone(DEFAULT_CONFIG);
  let activeAssets = { headerLogo: null, heroEmblem: null, favicon: null };
  let lastUpdatedAt = null;
  let previewMode = false;
  const sysMedia = window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;

  function getSchemeOverride() {
    const val = localStorage.getItem('hvn_theme_scheme');
    return val === 'light' || val === 'dark' ? val : null;
  }

  function resolveEffectiveScheme(cfg) {
    const ov = getSchemeOverride();
    if (ov) return ov;
    if (cfg.colorScheme === 'light') return 'light';
    if (cfg.colorScheme === 'system') return sysMedia && !sysMedia.matches ? 'light' : 'dark';
    return 'dark';
  }

  if (sysMedia && sysMedia.addEventListener) {
    sysMedia.addEventListener('change', () => {
      if (!getSchemeOverride() && activeConfig.colorScheme === 'system') {
        applyConfig(activeConfig, { preview: previewMode });
      }
    });
  }

  function syncSchemeButtonUi(scheme) {
    const btn = document.getElementById('theme-mode-btn');
    if (!btn) return;
    const isLight = scheme === 'light';
    btn.setAttribute('aria-pressed', isLight ? 'true' : 'false');
    btn.setAttribute('title', isLight ? 'Switch to Dark Mode' : 'Switch to Light Mode');
    btn.setAttribute('aria-label', isLight ? 'Switch to Dark Mode' : 'Switch to Light Mode');
    const icon = btn.querySelector('.material-symbols-outlined');
    if (icon) icon.textContent = isLight ? 'dark_mode' : 'light_mode';
  }

  function applyAssets(assets) {
    activeAssets = assets || { headerLogo: null, heroEmblem: null, favicon: null };
    const logoImg = document.getElementById('header-logo-img');
    const logoSvg = document.getElementById('header-logo-svg');
    if (logoImg && logoSvg) {
      if (activeAssets.headerLogo && activeAssets.headerLogo.url) {
        logoImg.src = activeAssets.headerLogo.url;
        logoImg.classList.remove('hidden');
        logoSvg.classList.add('hidden');
      } else {
        logoImg.classList.add('hidden');
        logoSvg.classList.remove('hidden');
      }
    }
    const emblemImg = document.getElementById('hero-emblem-img');
    const emblemSvg = document.getElementById('hero-emblem-svg');
    if (emblemImg && emblemSvg) {
      if (activeAssets.heroEmblem && activeAssets.heroEmblem.url) {
        emblemImg.src = activeAssets.heroEmblem.url;
        emblemImg.classList.remove('hidden');
        emblemSvg.classList.add('hidden');
      } else {
        emblemImg.classList.add('hidden');
        emblemSvg.classList.remove('hidden');
      }
    }
    const fav = document.getElementById('site-favicon');
    if (fav) fav.href = (activeAssets.favicon && activeAssets.favicon.url) || 'data:,';
  }

  function syncVisitorThemeSwitcher(cfg) {
    const sel = document.getElementById('visitor-theme-select');
    if (!sel) return;
    const allow = Boolean(cfg.testing && cfg.testing.allowVisitorThemes);
    sel.classList.toggle('hidden', !allow);
    if (!allow) return;
    if (!sel.dataset.populated) {
      sel.innerHTML = `<option value="">Default Theme</option>${PRESETS.map(p => `<option value="${p.id}">${p.label}</option>`).join('')}`;
      sel.dataset.populated = '1';
      sel.addEventListener('change', () => {
        if (!sel.value) localStorage.removeItem('hvn_visitor_preset');
        else localStorage.setItem('hvn_visitor_preset', sel.value);
        applyConfig(activeConfig, { preview: previewMode });
      });
    }
    sel.value = localStorage.getItem('hvn_visitor_preset') || '';
  }

  function applyConfig(rawConfig, options) {
    const opts = options || {};
    const cfg = sanitizeConfig(rawConfig);
    activeConfig = cfg;
    if (typeof opts.preview === 'boolean') previewMode = opts.preview;

    let renderCfg = cfg;
    if (!previewMode && cfg.testing && cfg.testing.allowVisitorThemes) {
      const vp = localStorage.getItem('hvn_visitor_preset');
      const found = vp && PRESETS.find(p => p.id === vp);
      if (found) renderCfg = sanitizeConfig(mergeConfig(cfg, found.patch));
    }

    const effectiveScheme = (opts.forceScheme === 'light' || opts.forceScheme === 'dark')
      ? opts.forceScheme
      : resolveEffectiveScheme(renderCfg);

    // Pull the independent Dark or Light color profile — zero generic fallback!
    const c = effectiveScheme === 'light' ? renderCfg.lightColors : renderCfg.darkColors;
    const l = renderCfg.layout;
    const t = renderCfg.typography;
    const g = renderCfg.glow || DEFAULT_CONFIG.glow;
    const m = renderCfg.motion || DEFAULT_CONFIG.motion;
    const bg = renderCfg.background || DEFAULT_CONFIG.background;

    const root = document.documentElement;
    root.style.colorScheme = effectiveScheme;
    root.dataset.themeScheme = effectiveScheme;
    root.dataset.btnShape = l.buttonStyle || 'pill';
    root.dataset.btnVariant = l.buttonVariant || 'gradient';
    root.dataset.btnSize = l.buttonSize || 'normal';
    root.dataset.btnHover = l.buttonHoverEffect || 'lift';
    root.dataset.cardStyle = l.cardStyle || 'glass';
    root.dataset.headerStyle = l.headerStyle || 'sticky';
    root.dataset.navStyle = l.navStyle || 'pills';
    root.dataset.heroLayout = l.heroLayout || 'split';
    root.dataset.heroTitle = l.heroTitleStyle || 'gradient';
    root.dataset.density = l.density || 'comfortable';
    root.dataset.motion = m.level || 'full';
    root.dataset.emblemAnim = m.emblemAnimation || 'float';
    root.dataset.cardLift = m.cardHoverLift || 'lift';
    root.dataset.rowAnim = m.rowAnimations === false ? 'false' : 'true';
    root.dataset.bgMode = bg.mode || 'shader';
    root.dataset.tableStriped = l.tableStriped ? 'true' : 'false';
    root.dataset.tableDividers = l.tableColDividers === false ? 'false' : 'true';
    root.dataset.tableHoverBar = l.tableHoverBar ? 'true' : 'false';
    root.dataset.monoRatings = t.monoRatings ? 'true' : 'false';
    root.dataset.logoShape = l.logoShape || 'original';

    const metaScheme = document.querySelector('meta[name="color-scheme"]');
    if (metaScheme) metaScheme.content = effectiveScheme;
    syncSchemeButtonUi(effectiveScheme);
    syncVisitorThemeSwitcher(cfg);

    const glassAlpha = Math.max(0.45, Math.min(1, Number(l.cardGlassOpacity) || 1));
    const borderAlpha = Math.max(0.02, Math.min(0.85, Number(c.borderOpacity) || 0.16));
    const borderHoverAlpha = Math.min(0.95, borderAlpha * 1.9);
    const dividerAlpha = Math.max(0.02, borderAlpha * 0.6);

    const glowOn = Boolean(g.enabled);
    const gInt = glowOn ? Math.max(0, Math.min(2, Number(g.intensity) ?? 1)) : 0;
    const gSpread = glowOn ? Math.max(0, Math.min(64, Number(g.spreadPx) ?? 24)) : 0;
    const gCol1 = g.colorMode === 'custom' ? g.customColor : c.accentPrimary;
    const gCol2 = g.colorMode === 'dual' ? c.accentSecondary : gCol1;
    const shadowAlpha = Math.max(0, Math.min(0.85, (Number(g.shadowIntensity) ?? 0.45) * 0.55));

    const maxWidthVal = l.maxWidthPx === 0 ? 'none' : `${Math.max(1120, Math.min(1680, Number(l.maxWidthPx) || 1400))}px`;

    const vars = {
      '--bg-color': c.bgColor,
      '--surface-bar': c.surfaceBar,
      '--surface-bar-bg': glassAlpha < 0.99 ? hexToRgba(c.surfaceBar, Math.min(0.97, glassAlpha + 0.04)) : c.surfaceBar,
      '--card-bg': glassAlpha < 0.99 ? hexToRgba(c.cardBg, glassAlpha) : c.cardBg,
      '--card-bg-solid': c.cardBg,
      '--card-bg-h': glassAlpha < 0.99 ? hexToRgba(c.cardBgHover, Math.min(1, glassAlpha + 0.06)) : c.cardBgHover,
      '--modal-bg': c.modalBg,
      '--border': hexToRgba(c.borderColor, borderAlpha),
      '--border-h': hexToRgba(c.borderColor, borderHoverAlpha),
      '--col-divider': hexToRgba(c.borderColor, dividerAlpha),
      '--border-width': `${Math.max(0, Math.min(3, Math.round(Number(l.borderWidthPx) ?? 1)))}px`,
      '--accent-blue': c.accentPrimary,
      '--accent-purp': c.accentSecondary,
      '--accent-soft': hexToRgba(c.accentPrimary, 0.14),
      '--accent-soft-h': hexToRgba(c.accentPrimary, 0.24),
      '--accent-border-active': hexToRgba(c.accentPrimary, 0.42),
      '--text': c.text,
      '--text-muted': c.textMuted,
      '--text-dim': c.textDim,
      '--btn-primary-bg': c.btnPrimaryBg,
      '--btn-primary-bg-end': c.btnPrimaryBgEnd,
      '--btn-primary-text': c.btnPrimaryText,
      '--btn-primary-shadow': glowOn ? hexToRgba(gCol1, Math.min(0.65, 0.28 * gInt)) : 'transparent',
      '--btn-secondary-bg': c.btnSecondaryBg,
      '--btn-secondary-text': c.btnSecondaryText,
      '--btn-secondary-border': c.btnSecondaryBorder || hexToRgba(c.text, 0.22),
      '--btn-gradient-angle': `${Math.max(0, Math.min(360, Number(l.btnGradientAngle) ?? 135))}deg`,
      '--btn-border-width': `${Math.max(0, Math.min(3, Math.round(Number(l.buttonBorderWidthPx) ?? 1)))}px`,
      '--btn-font-weight': String(l.buttonFontWeight || 600),
      '--btn-transform': l.buttonUppercase ? 'uppercase' : 'none',
      '--green': c.green,
      '--red': c.red,
      '--gold': c.gold,
      '--radius': `${Math.max(0, Math.min(28, Number(l.radius) || 0))}px`,
      '--radius-sm': `${Math.max(0, Math.min(16, Number(l.radiusSm) || 0))}px`,
      '--card-blur': `${Math.max(0, Math.min(24, Number(l.cardBlurPx) || 0))}px`,
      '--max-width': maxWidthVal,
      '--font-heading': resolveFontStack(t.fontHeading, 'heading'),
      '--font-data': resolveFontStack(t.fontBody, 'body'),
      '--font-mono': resolveFontStack(t.fontMono, 'mono'),
      '--font-scale': String(Math.max(0.85, Math.min(1.25, Number(t.fontScale) || 1))),
      '--heading-weight': String(t.headingWeight || 700),
      '--heading-tracking': `${Number(t.headingTracking ?? -0.01)}em`,
      '--heading-transform': t.headingTransform || 'none',
      '--line-height': String(Math.max(1.3, Math.min(1.85, Number(t.lineHeight) || 1.55))),
      '--logo-height': `${Math.max(20, Math.min(40, Number(l.headerLogoHeightPx) || 24))}px`,
      '--emblem-size': `${Math.max(140, Math.min(300, Number(l.heroEmblemSizePx) || 240))}px`,
      '--bg-gradient-angle': `${Math.max(0, Math.min(360, Number(bg.gradientAngle) ?? 135))}deg`,
      '--hero-glow-1': glowOn && g.heroGlow > 0 ? hexToRgba(gCol1, Math.min(0.85, 0.4 * gInt * g.heroGlow)) : 'transparent',
      '--hero-glow-2': glowOn && g.heroGlow > 0 ? hexToRgba(gCol2, Math.min(0.7, 0.24 * gInt * g.heroGlow)) : 'transparent',
      '--glow-card-hover': glowOn && g.cardHoverGlow > 0
        ? `0 0 ${Math.round(gSpread * 1.15)}px ${hexToRgba(gCol1, Math.min(0.65, 0.26 * gInt * g.cardHoverGlow))}`
        : 'none',
      '--glow-btn-hover': glowOn && g.buttonGlow > 0
        ? `0 0 ${Math.round(gSpread * 0.85)}px ${hexToRgba(gCol1, Math.min(0.7, 0.34 * gInt * g.buttonGlow))}`
        : 'none',
      '--glow-nav-active': glowOn && g.navGlow > 0
        ? `0 0 ${Math.round(gSpread * 0.55)}px ${hexToRgba(gCol1, Math.min(0.6, 0.28 * gInt * g.navGlow))}`
        : 'none',
      '--card-shadow': shadowAlpha > 0.01 ? `0 4px 20px rgba(0, 0, 0, ${shadowAlpha.toFixed(3)})` : 'none',
      '--card-shadow-h': shadowAlpha > 0.01 ? `0 10px 30px rgba(0, 0, 0, ${Math.min(0.85, shadowAlpha * 1.35).toFixed(3)})` : 'none',
    };

    for (const [prop, val] of Object.entries(vars)) root.style.setProperty(prop, val);
    syncGoogleFonts(t);

    // Module visibility toggles
    const toggle = (sel, show) => { const el = document.querySelector(sel); if (el) el.classList.toggle('hidden', !show); };
    toggle('.hero-graphic', l.showHeroEmblem);
    toggle('#live-stats-strip', l.showStatsStrip !== false);
    toggle('.feature-grid', l.showFeatureCards !== false);
    toggle('#home-insights-strip', l.showInsightsStrip !== false);

    // Branding copy
    const heroSubtitle = document.getElementById('hero-subtitle-text');
    if (heroSubtitle && cfg.branding.heroSubtitle) heroSubtitle.textContent = cfg.branding.heroSubtitle;

    const banner = document.getElementById('site-announcement');
    const bannerText = document.getElementById('site-announcement-text');
    const bannerLink = document.getElementById('site-announcement-link');
    const bannerDismiss = document.getElementById('site-announcement-dismiss');
    if (banner && bannerText) {
      const msg = String(cfg.branding.announcementText || '').trim();
      const dismissKey = `hvn_ann_dismissed_${msg.slice(0, 32)}`;
      const dismissed = Boolean(cfg.branding.announcementDismissible && sessionStorage.getItem(dismissKey) === '1');
      const show = Boolean(cfg.branding.announcementEnabled && msg && (previewMode || !dismissed));
      banner.classList.toggle('hidden', !show);
      banner.dataset.tone = cfg.branding.announcementTone || 'info';
      bannerText.textContent = msg;
      if (bannerLink) {
        const href = String(cfg.branding.announcementLink || '').trim();
        if (href && isSafeLink(href)) {
          bannerLink.href = href;
          bannerLink.classList.remove('hidden');
          if (href.startsWith('https://')) { bannerLink.target = '_blank'; bannerLink.rel = 'noopener noreferrer'; }
          else { bannerLink.removeAttribute('target'); bannerLink.removeAttribute('rel'); }
        } else bannerLink.classList.add('hidden');
      }
      if (bannerDismiss) {
        bannerDismiss.classList.toggle('hidden', !cfg.branding.announcementDismissible);
        bannerDismiss.onclick = () => { sessionStorage.setItem(dismissKey, '1'); banner.classList.add('hidden'); };
      }
    }

    const footerNote = document.getElementById('footer-sync-badge');
    if (footerNote && cfg.branding.footerNote) {
      // A saved default note keeps the formula name of its time; a custom note stays as it is.
      const normalizedNote = /^Live API Sync · HvN Elo \(hvn-(teammate-v1|elo-v2)\)$/.test(cfg.branding.footerNote)
        ? 'Live API Sync · HvN Elo (hvn-elo-v2.1)'
        : cfg.branding.footerNote;
      footerNote.textContent = normalizedNote;
      footerNote.dataset.customNote = normalizedNote;
    }

    const canaryBadge = document.getElementById('canary-env-badge');
    if (canaryBadge) canaryBadge.classList.toggle('hidden', !cfg.testing.canaryBadge);

    // Shader palette resolution
    let resolvedShaderHex = null;
    if (bg.shaderPaletteMode === 'theme') {
      resolvedShaderHex = [c.bgColor, c.accentPrimary, c.accentSecondary];
    } else if (bg.shaderPaletteMode === 'custom') {
      resolvedShaderHex = effectiveScheme === 'light'
        ? [bg.shaderLightBase, bg.shaderLightA, bg.shaderLightB]
        : [bg.shaderDarkBase, bg.shaderDarkA, bg.shaderDarkB];
    }

    window.__hvnGeminifyEnabled = bg.geminifyEnabled !== false;
    if (typeof window.setAmbientBgConfig === 'function') {
      window.setAmbientBgConfig(
        {
          ...bg,
          timeScale: m.level === 'none' ? 0 : m.level === 'reduced' ? Math.min(0.4, bg.timeScale) : bg.timeScale,
          lightMode: effectiveScheme === 'light',
          resolvedShaderHex,
        },
        { forceMode: Boolean(opts.forceBgMode) }
      );
    }
    if (opts.forceBgMode && typeof window.syncBgToggleUiExternal === 'function') {
      window.syncBgToggleUiExternal(bg.mode === 'shader');
    }

    return cfg;
  }

  async function loadConfig() {
    try {
      const res = await fetch('/api/config', { headers: { Accept: 'application/json' } });
      if (!res.ok) return activeConfig;
      const data = await res.json();
      lastUpdatedAt = data.updatedAt || null;
      if (data.assets) applyAssets(data.assets);
      return applyConfig(data.config || DEFAULT_CONFIG, { preview: false });
    } catch (_) {
      return activeConfig;
    }
  }

  function toggleUserScheme() {
    const current = resolveEffectiveScheme(activeConfig);
    const next = current === 'light' ? 'dark' : 'light';
    localStorage.setItem('hvn_theme_scheme', next);
    applyConfig(activeConfig, { preview: previewMode });
    window.dispatchEvent(new CustomEvent('hvn:scheme-changed', { detail: { scheme: next } }));
    return next;
  }

  function setUserScheme(scheme) {
    if (scheme !== 'light' && scheme !== 'dark') return;
    if (resolveEffectiveScheme(activeConfig) !== scheme) toggleUserScheme();
    else localStorage.setItem('hvn_theme_scheme', scheme);
  }

  function clearUserScheme() {
    localStorage.removeItem('hvn_theme_scheme');
    localStorage.removeItem('hvn_visitor_preset');
    applyConfig(activeConfig, { preview: previewMode });
  }

  window.hvnTheme = {
    FONT_CATALOG,
    MONO_FONT_CATALOG,
    FONT_LIST,
    MONO_FONT_LIST,
    FONT_PAIRINGS,
    BUTTON_SHAPES,
    BUTTON_VARIANTS,
    BUTTON_PALETTES,
    GLOW_PRESETS,
    PALETTES,
    PRESETS,
    getDefaultConfig: () => deepClone(DEFAULT_CONFIG),
    getConfig: () => deepClone(activeConfig),
    getAssets: () => deepClone(activeAssets),
    getUpdatedAt: () => lastUpdatedAt,
    setUpdatedAt: ts => { lastUpdatedAt = ts || null; },
    isPreviewMode: () => previewMode,
    getEffectiveScheme: () => resolveEffectiveScheme(activeConfig),
    toggleUserScheme,
    setUserScheme,
    clearUserScheme,
    loadPreviewFontBatch,
    generateDualPaletteFromSeed,
    deriveOppositePalette,
    sanitizeConfig,
    mergeConfig,
    applyAssets,
    applyConfig,
    loadConfig,
  };

  loadConfig();
})();
