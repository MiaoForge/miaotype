import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./styles.css";
import { App } from "./App";
import { Overlay } from "./Overlay";

const hash = window.location.hash;

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    {hash === "#capsule" ? (
      <Overlay mode="capsule" />
    ) : hash === "#draft" ? (
      <Overlay mode="draft" />
    ) : (
      <App />
    )}
  </StrictMode>,
);
