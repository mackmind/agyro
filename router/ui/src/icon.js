// Inline small vector icon for agyro (full-size antique brass gyroscope + Antigravity ! on the right)
export const AGYRO_ICON_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" fill="none">
  <defs>
    <linearGradient id="brass-outer" x1="12" y1="22" x2="84" y2="106" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#F8DE9A"/>
      <stop offset="30%" stop-color="#C99738"/>
      <stop offset="65%" stop-color="#7D5618"/>
      <stop offset="100%" stop-color="#E5B95C"/>
    </linearGradient>
    <linearGradient id="brass-disc" x1="16" y1="52" x2="80" y2="76" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#8A601C"/>
      <stop offset="28%" stop-color="#F8DE9A"/>
      <stop offset="56%" stop-color="#C89333"/>
      <stop offset="82%" stop-color="#6E4912"/>
      <stop offset="100%" stop-color="#DFB254"/>
    </linearGradient>
    <linearGradient id="brass-axle" x1="44" y1="18" x2="52" y2="110" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#F8DE9A"/>
      <stop offset="50%" stop-color="#B8862D"/>
      <stop offset="100%" stop-color="#704B14"/>
    </linearGradient>
    <linearGradient id="agy-blue" x1="95" y1="16" x2="113" y2="112" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#60A5FA"/>
      <stop offset="50%" stop-color="#2563EB"/>
      <stop offset="100%" stop-color="#1D4ED8"/>
    </linearGradient>
    <radialGradient id="agy-red-bar" cx="76%" cy="84%" r="68%" fx="76%" fy="84%">
      <stop offset="0%" stop-color="#EF4444" stop-opacity="0.96"/>
      <stop offset="52%" stop-color="#EA4335" stop-opacity="0.58"/>
      <stop offset="100%" stop-color="#2563EB" stop-opacity="0"/>
    </radialGradient>
    <radialGradient id="agy-red-dot" cx="70%" cy="72%" r="72%" fx="70%" fy="72%">
      <stop offset="0%" stop-color="#EF4444" stop-opacity="0.95"/>
      <stop offset="55%" stop-color="#EA4335" stop-opacity="0.55"/>
      <stop offset="100%" stop-color="#2563EB" stop-opacity="0"/>
    </radialGradient>
  </defs>
  <g>
    <rect x="42.5" y="15" width="11" height="11" rx="2.8" fill="url(#brass-axle)" stroke="#5A3B0E" stroke-width="1.2"/>
    <rect x="42.5" y="102" width="11" height="11" rx="2.8" fill="url(#brass-axle)" stroke="#5A3B0E" stroke-width="1.2"/>
    <circle cx="48" cy="64" r="38" stroke="url(#brass-outer)" stroke-width="7.5"/>
    <circle cx="48" cy="64" r="38" stroke="#5A3B0E" stroke-opacity="0.48" stroke-width="1.2"/>
    <line x1="48" y1="26" x2="48" y2="102" stroke="url(#brass-axle)" stroke-width="6.5" stroke-linecap="round"/>
    <ellipse cx="48" cy="68.5" rx="32" ry="12" transform="rotate(-14 48 68.5)" fill="#5C3D10"/>
    <ellipse cx="48" cy="63.5" rx="32" ry="12" transform="rotate(-14 48 63.5)" fill="url(#brass-disc)" stroke="#5A3B0E" stroke-width="1.2"/>
    <ellipse cx="48" cy="63.5" rx="20.5" ry="7.4" transform="rotate(-14 48 63.5)" stroke="#6E4912" stroke-opacity="0.58" stroke-width="1.4"/>
    <ellipse cx="48" cy="62.2" rx="8.2" ry="4.2" transform="rotate(-14 48 62.2)" fill="#F8DE9A" stroke="#6E4912" stroke-width="1.1"/>
    <circle cx="48" cy="27.5" r="4.6" fill="#F8DE9A" stroke="#6E4912" stroke-width="1.1"/>
    <circle cx="48" cy="100.5" r="4.6" fill="#E5B95C" stroke="#6E4912" stroke-width="1.1"/>
    <circle cx="10" cy="64" r="4.5" fill="#F5D384" stroke="#6E4912" stroke-width="1.1"/>
    <circle cx="86" cy="64" r="4.5" fill="#F5D384" stroke="#6E4912" stroke-width="1.1"/>
  </g>
  <g>
    <path d="M94.5 25 C94.5 19.5 98.5 16 104 16 C109.5 16 113.5 19.5 113.5 25 L110.2 74 C109.8 78.8 107.2 82 104 82 C100.8 82 98.2 78.8 97.8 74 Z" fill="url(#agy-blue)"/>
    <path d="M94.5 25 C94.5 19.5 98.5 16 104 16 C109.5 16 113.5 19.5 113.5 25 L110.2 74 C109.8 78.8 107.2 82 104 82 C100.8 82 98.2 78.8 97.8 74 Z" fill="url(#agy-red-bar)"/>
    <path d="M98.5 25 C98.5 21.8 100.5 19.8 103 19.8" stroke="#DBEAFE" stroke-opacity="0.58" stroke-width="1.8" stroke-linecap="round"/>
    <circle cx="104" cy="102" r="9.5" fill="url(#agy-blue)"/>
    <circle cx="104" cy="102" r="9.5" fill="url(#agy-red-dot)"/>
    <circle cx="101.2" cy="98.8" r="2.2" fill="#DBEAFE" fill-opacity="0.62"/>
  </g>
</svg>`;

export function agyroIconSvg(size = 22) {
  const s = Number(size) || 22;
  return AGYRO_ICON_SVG.replace(
    '<svg ',
    `<svg class="brand-icon" width="${s}" height="${s}" aria-hidden="true" `,
  );
}
