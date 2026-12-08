import { StrictMode } from "react"
import { createRoot } from "react-dom/client"

import { ReportApp } from "./components/report-app"
import { readEmbeddedReport } from "./parse"
import "./styles.css"
import "./standalone.css"

const container = document.getElementById("root")
if (container) {
  createRoot(container).render(
    <StrictMode>
      <ReportApp initial={readEmbeddedReport()} />
    </StrictMode>
  )
}
