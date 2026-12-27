import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { applyAppearanceToDocument, loadAppearancePreferences } from "../ui";
import "../ui/styles/index.css";
import "./sample.css";
import { App } from "./App";

// Before the first drawing, so that the page never flashes in other colors.
applyAppearanceToDocument(loadAppearancePreferences());
createRoot(document.getElementById("root")!).render(<StrictMode><App /></StrictMode>);
