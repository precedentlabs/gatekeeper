import { spawn } from "node:child_process";
import { once } from "node:events";
import { createInterface } from "node:readline";

/**
 * Starts the demo server for all tests and returns what stops it. It removes its folder then and on
 * Ctrl+C, but not when it is killed, which on Windows happens when this process is.
 */
export default async function start() {
  const args = ["run", "--quiet", "-p", "gatekeeper", "--example", "demo", "--", "--e2e"];
  const demo = spawn("cargo", args, { stdio: ["pipe", "pipe", "inherit"] });
  const ended = once(demo, "exit");
  const stop = async () => {
    demo.stdin.end();
    await ended;
  };

  // The tests run in processes that inherit the environment.
  for await (const line of createInterface(demo.stdout)) {
    const [, key, url] = /^(Everyday|Admin|Service) key: +(\S+)\/gatekeeper\/$/.exec(line) ?? [];
    if (key) process.env[`${key.toUpperCase()}_URL`] = url;
    const { EVERYDAY_URL, ADMIN_URL, SERVICE_URL } = process.env;
    if (EVERYDAY_URL && ADMIN_URL && SERVICE_URL) return stop;
  }
  throw new Error("the demo server did not start");
}
