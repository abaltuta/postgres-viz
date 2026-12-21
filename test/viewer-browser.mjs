import { spawn, spawnSync } from "node:child_process";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const pages = [
  "/test/viewer-browser.html",
  "/test/viewer-baseline-open.html",
  "/test/viewer-baseline-highlight.html",
  "/test/viewer-commerce.html",
];
const assets = new Map([
  ["/examples/commerce/commerce.pgviz.json", "application/json"],
  ...pages.map((path) => [path, "text/html"]),
  ["/dist/viewer/index.html", "text/html"],
  ["/dist/viewer/main.js", "application/javascript"],
  ["/dist/viewer/style.css", "text/css"],
]);
const server = createServer(async (req, res) => {
  if(req.method==="POST" && req.url==="/dist/viewer/review"){
    const chunks=[];
    for await(const chunk of req)chunks.push(chunk);
    const bin=join(root,"dist",process.platform==="win32"?"postgres-viz.exe":"postgres-viz");
    const run=spawnSync(bin,["review","--file",join(root,"examples/commerce/commerce.pgviz.json"),"--json","-"],{input:Buffer.concat(chunks),timeout:5000});
    return res.writeHead(run.status===0?200:400).end(run.status===0?run.stdout:run.stderr);
  }
  const path = req.url === "/dist/viewer/snapshot.json"
    ? "/examples/commerce/commerce.pgviz.json"
    : req.url.split("?")[0];
  const type = assets.get(path);
  if (!type) return res.writeHead(404).end();
  try {
    const contents = await readFile(join(root, path));
    res.writeHead(200, { "Content-Type": type }).end(contents);
  } catch {
    res.writeHead(404).end();
  }
});
await new Promise((resolve, reject) =>
  server.once("error", reject).listen(0, "127.0.0.1", resolve),
);
async function checkPage(path) {
  const url = "http://127.0.0.1:" + server.address().port + path;
  const child = spawn(
    process.env.CHROME_BIN || "chromium",
    [
      "--headless",
      "--disable-gpu",
      "--no-sandbox",
      "--dump-dom",
      "--virtual-time-budget=12000",
      url,
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );
  let html = "",
    stderr = "";
  child.stdout.setEncoding("utf8").on("data", (chunk) => (html += chunk));
  child.stderr.setEncoding("utf8").on("data", (chunk) => (stderr += chunk));
  const timer = setTimeout(() => child.kill(), 30000);
  try {
    const code = await new Promise((resolve, reject) =>
      child.once("error", reject).once("exit", resolve),
    );
    const result = html.match(/<output id="result">([^<]+)<\/output>/)?.[1];
    if (code !== 0 || result !== "PASS")
      throw Error(path + ": " + (result || stderr || code));
  } finally {
    clearTimeout(timer);
  }
}
try {
  for (const page of pages) await checkPage(page);
  console.log("Viewer browser tests passed (" + pages.length + " pages)");
} finally {
  server.close();
}
