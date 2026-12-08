import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmod, cp, mkdir, mkdtemp, readFile, rename, rm, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import vsce from "@vscode/vsce";

// Stage one platform at a time so the local development extension keeps its host binary.
const output = resolve("release/assets");
await mkdir(output, { recursive: true });
const stage = await mkdtemp(resolve("release/.pack-"));
const artifacts = [];
const host = (process.platform === "win32" ? "windows" : process.platform) + "-" +
  (process.arch === "x64" ? "amd64" : process.arch);

function zip(name, cwd, files) {
  execFileSync("zip", ["-q", "-X", "-9", join(stage, name), ...files], { cwd });
  artifacts.push(name);
}

try {
  for (const [os, vscodeOS] of [
    ["darwin", "darwin"],
    ["linux", "linux"],
    ["windows", "win32"],
  ]) {
    for (const [arch, vscodeArch] of [
      ["amd64", "x64"],
      ["arm64", "arm64"],
    ]) {
      const platform = os + "-" + arch;
      if (process.argv.includes("--host") && platform !== host) continue;
      const suffix = os === "windows" ? ".exe" : "";
      const binaries = ["postgres-viz" + suffix, "postgres-viz-analyzer" + suffix];
      const notice = "THIRD-PARTY-NOTICES.txt";
      const cli = join(stage, platform);
      await mkdir(cli);
      for (const binary of binaries) {
        await cp(join("release", platform, binary), join(cli, binary));
        if (os !== "windows") await chmod(join(cli, binary), 0o755);
      }
      await cp(join("release", platform, notice), join(cli, notice));
      await cp("LICENSE", join(cli, "LICENSE"));
      zip("postgres-viz-" + platform + ".zip", cli, [...binaries, "LICENSE", notice]);

      const extension = join(cli, "extension");
      await mkdir(join(extension, "dist"), { recursive: true });
      await cp("editors/vscode/package.json", join(extension, "package.json"));
      await cp("editors/vscode/README.md", join(extension, "README.md"));
      await cp("LICENSE", join(extension, "LICENSE"));
      await cp("editors/vscode/dist/extension.js", join(extension, "dist/extension.js"));
      await cp("dist/viewer", join(extension, "dist/viewer"), { recursive: true });
      for (const binary of binaries) await cp(join(cli, binary), join(extension, "dist", binary));
      await cp(join(cli, notice), join(extension, notice));
      const target = vscodeOS + "-" + vscodeArch;
      const name = "postgres-viz-" + target + ".vsix";
      await vsce.createVSIX({
        cwd: extension,
        packagePath: join(stage, name),
        target,
        dependencies: false,
        allowMissingRepository: true,
      });
      artifacts.push(name);
    }
  }
  const zed = join(stage, "zed");
  await cp("editors/zed", zed, { recursive: true, filter: (path) => !path.split(/[\\/]/).pop().startsWith(".") });
  await cp("LICENSE", join(zed, "LICENSE"));
  execFileSync("zip", ["-q", "-X", "-9", "-r", "postgres-viz-zed.zip", "zed"], { cwd: stage });
  artifacts.push("postgres-viz-zed.zip");
  const vim = join(stage, "vim");
  await cp("editors/vim/plugin", join(vim, "plugin"), { recursive: true });
  await cp("editors/vim/README.md", join(vim, "README.md"));
  await cp("LICENSE", join(vim, "LICENSE"));
  zip("postgres-viz-vim.zip", vim, ["plugin/postgres-viz.vim", "README.md", "LICENSE"]);
  const sums = [];
  for (const name of artifacts.sort()) {
    const hash = createHash("sha256")
      .update(await readFile(join(stage, name)))
      .digest("hex");
    sums.push(hash + "  " + name);
  }
  await writeFile(join(stage, "SHA256SUMS"), sums.join("\n") + "\n");
  for (const name of [...artifacts, "SHA256SUMS"]) {
    await rename(join(stage, name), join(output, name));
  }
  console.log(`Packaged ${artifacts.length} archives in release/assets`);
} finally {
  await rm(stage, { recursive: true, force: true });
}
