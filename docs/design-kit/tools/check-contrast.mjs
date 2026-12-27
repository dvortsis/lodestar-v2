// Checks the colors of every skin and palette: npm run contrast. Run it after each change of a color.
import { createServer } from "vite";
const server = await createServer({ server: { middlewareMode: true }, appType: "custom", logLevel: "error", optimizeDeps: { noDiscovery: true } });
const { SKINS } = await server.ssrLoadModule("/ui/skins.ts"), { PALETTES, contrastRatio } = await server.ssrLoadModule("/ui/palettes.ts");
const PAIRS = [["text", "bg"], ["text", "surface"], ["text", "surfaceAlt"], ["muted", "surface"], ["accentText", "accent"], ["danger", "surface"], ["success", "surface"], ["warning", "surface"]];
let faults = 0, lowest = Infinity;
const sets = [...SKINS.flatMap(skin => ["light", "dark"].map(scheme => [`${skin.id} ${scheme}`, skin[scheme]])), ...PALETTES.map(palette => [palette.id, palette.tokens])];
for (const [name, tokens] of sets) {
  for (const [a, b] of PAIRS) {
    const ratio = contrastRatio(tokens[a], tokens[b]);
    lowest = Math.min(lowest, ratio);
    if (ratio < 4.5) { faults++; console.log(`${name}: ${a} on ${b} is ${ratio.toFixed(2)}, and needs 4.5`); }
  }
  // The frame of a control is `border`, or `muted` where the border is too faint.
  const frame = Math.max(contrastRatio(tokens.border, tokens.surface), contrastRatio(tokens.muted, tokens.surface));
  if (frame < 3) { faults++; console.log(`${name}: no control border reaches 3`); }
}
console.log(`${sets.length} sets of colors, ${PAIRS.length} text pairs each. Lowest ratio ${lowest.toFixed(2)}. ${faults} faults.`);
await server.close();
process.exit(faults ? 1 : 0);
