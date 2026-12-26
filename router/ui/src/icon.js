// Inline vector icon for agyro (Antigravity blue -> localized red pillar + antique brass gyroscope)
export const AGYRO_ICON_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" fill="none">
  <defs>
    <linearGradient id="agyro-blue" x1="56" y1="12" x2="72" y2="70" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#60A5FA"/>
      <stop offset="45%" stop-color="#2563EB"/>
      <stop offset="100%" stop-color="#1D4ED8"/>
    </linearGradient>
    <radialGradient id="agyro-red-bloom" cx="76%" cy="84%" r="62%" fx="76%" fy="84%">
      <stop offset="0%" stop-color="#EF4444" stop-opacity="0.96"/>
      <stop offset="52%" stop-color="#EA4335" stop-opacity="0.58"/>
      <stop offset="100%" stop-color="#2563EB" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="brass-outer" x1="42" y1="76" x2="86" y2="116" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#F6D88C"/>
      <stop offset="28%" stop-color="#C99738"/>
      <stop offset="62%" stop-color="#7D5618"/>
      <stop offset="100%" stop-color="#E5B95C"/>
    </linearGradient>
    <linearGradient id="brass-disc" x1="44" y1="90" x2="84" y2="102" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#8A601C"/>
      <stop offset="30%" stop-color="#F8DE9A"/>
      <stop offset="58%" stop-color="#C89333"/>
      <stop offset="85%" stop-color="#6E4912"/>
      <stop offset="100%" stop-color="#DFB254"/>
    </linearGradient>
    <linearGradient id="brass-axle" x1="60" y1="76" x2="68" y2="116" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#F8DE9A"/>
      <stop offset="50%" stop-color="#B8862D"/>
      <stop offset="100%" stop-color="#704B14"/>
    </linearGradient>
  </defs>
  <path d="M51 24 C51 16 56.5 11 64 11 C71.5 11 77 16 77 24 L72.5 60 C72 65.5 68.5 69 64 69 C59.5 69 56 65.5 55.5 60 Z" fill="url(#agyro-blue)"/>
  <path d="M51 24 C51 16 56.5 11 64 11 C71.5 11 77 16 77 24 L72.5 60 C72 65.5 68.5 69 64 69 C59.5 69 56 65.5 55.5 60 Z" fill="url(#agyro-red-bloom)"/>
  <path d="M56 23 C56 18.5 59 15.5 62.5 15.5" stroke="#DBEAFE" stroke-opacity="0.55" stroke-width="2.2" stroke-linecap="round"/>
  <g>
    <rect x="61.8" y="74.5" width="4.4" height="5" rx="1.2" fill="url(#brass-axle)"/>
    <rect x="61.8" y="112.5" width="4.4" height="5" rx="1.2" fill="url(#brass-axle)"/>
    <circle cx="64" cy="96" r="18.5" stroke="url(#brass-outer)" stroke-width="4"/>
    <circle cx="64" cy="96" r="18.5" stroke="#5A3B0E" stroke-opacity="0.45" stroke-width="0.9"/>
    <circle cx="45.5" cy="96" r="2.2" fill="#F5D384" stroke="#6E4912" stroke-width="0.8"/>
    <circle cx="82.5" cy="96" r="2.2" fill="#F5D384" stroke="#6E4912" stroke-width="0.8"/>
    <line x1="64" y1="79" x2="64" y2="113" stroke="url(#brass-axle)" stroke-width="3.2" stroke-linecap="round"/>
    <ellipse cx="64" cy="96" rx="15" ry="5.5" transform="rotate(-12 64 96)" stroke="#704B14" stroke-width="1.4" stroke-opacity="0.65"/>
    <ellipse cx="64" cy="97.5" rx="15.8" ry="5.8" transform="rotate(-12 64 97.5)" fill="#5C3D10"/>
    <ellipse cx="64" cy="95.2" rx="15.8" ry="5.8" transform="rotate(-12 64 95.2)" fill="url(#brass-disc)" stroke="#5A3B0E" stroke-width="0.9"/>
    <ellipse cx="64" cy="95.2" rx="10.2" ry="3.6" transform="rotate(-12 64 95.2)" stroke="#6E4912" stroke-opacity="0.55" stroke-width="0.9"/>
    <ellipse cx="64" cy="94.5" rx="4.2" ry="2.2" transform="rotate(-12 64 94.5)" fill="#F8DE9A" stroke="#6E4912" stroke-width="0.8"/>
    <circle cx="64" cy="79.5" r="2.4" fill="#F8DE9A" stroke="#6E4912" stroke-width="0.8"/>
    <circle cx="64" cy="112.5" r="2.4" fill="#E5B95C" stroke="#6E4912" stroke-width="0.8"/>
  </g>
</svg>`;

export function agyroIconSvg(size = 22) {
  const s = Number(size) || 22;
  return AGYRO_ICON_SVG.replace(
    '<svg ',
    `<svg class="brand-icon" width="${s}" height="${s}" aria-hidden="true" `,
  );
}
