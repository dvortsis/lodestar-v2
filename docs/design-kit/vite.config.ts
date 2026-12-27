import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";
import { viteSingleFile } from "vite-plugin-singlefile";

// The build puts the whole sample app into one HTML file, which opens without a server.
export default defineConfig({ plugins: [react(), viteSingleFile()] });
