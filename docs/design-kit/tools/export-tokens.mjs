// Writes tokens.json from ui/skins.ts and ui/palettes.ts: npm run tokens
import { writeFileSync } from "node:fs";
import { createServer } from "vite";
const server = await createServer({ server: { middlewareMode: true }, appType: "custom", logLevel: "error", optimizeDeps: { noDiscovery: true } });
const { SKINS, FONT_SCALES } = await server.ssrLoadModule("/ui/skins.ts"), { PALETTES, DENSITY_PADDING } = await server.ssrLoadModule("/ui/palettes.ts");
writeFileSync("tokens.json", JSON.stringify({ skins: SKINS, palettes: PALETTES, density: DENSITY_PADDING, fontScale: FONT_SCALES }, null, 2) + "\n");
await server.close();
