import { defineConfig } from "vite";
import { sveltekit } from "@sveltejs/kit/vite";
// @ts-expect-error node:child_process is a nodejs module
import { execFileSync } from "node:child_process";

// @ts-expect-error process is a nodejs global
const host = process.env.TAURI_DEV_HOST;

/** @param {string[]} args */
function git(...args) {
  return execFileSync("git", args, { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
}

// The short commit this build is made from, with "-dirty" if the content of tracked files differs from it.
function getBuildCommit() {
  try {
    const commit = git("rev-parse", "--short", "HEAD");
    // Not `git status`, which also lists files where only the line endings or timestamps changed
    return git("diff", "--numstat", "HEAD") ? `${commit}-dirty` : commit;
  } catch {
    return "unknown";
  }
}

// https://vitejs.dev/config/
export default defineConfig(async () => ({
  plugins: [sveltekit()],
  define: {
    __BUILD_COMMIT__: JSON.stringify(getBuildCommit()),
  },

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: 9435,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      // 3. tell vite to ignore watching `src-tauri`
      ignored: ["**/src-tauri/**"],
    },
  },
}));
