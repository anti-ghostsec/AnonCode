import { parentPort } from "node:worker_threads"

// Stands in for a photon worker that gets stuck on its first request and never replies.
const port = parentPort
if (port) {
  port.on("message", () => setInterval(() => {}, 1_000))
  port.postMessage({ _tag: "Ready" })
}
