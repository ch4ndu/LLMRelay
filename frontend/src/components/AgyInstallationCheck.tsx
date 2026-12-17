import { useEffect, useRef, useState } from "react";
import { inspectAgyInstallation } from "../api";
import type { AgyInstallation, GeminiQuota } from "../types";

function QuotaDetails({ quota }: { quota: GeminiQuota }) {
  switch (quota.state) {
    case "unsupported":
      return <p>Gemini quota checks are unavailable for this CLI and platform. Check usage in AGY.</p>;
    case "unchecked":
      return <p>Gemini quota was not checked. Check usage in the AGY CLI.</p>;
    case "unknown":
      return <p>Gemini quota unavailable. Choose Check AGY status to retry.</p>;
    case "failed":
    case "available":
      return <>
        {quota.checkedAt && <p>Quota checked <time dateTime={quota.checkedAt}>{new Date(quota.checkedAt).toLocaleString()}</time>.</p>}
        {quota.state === "failed"
          ? <p>Gemini quota check failed. Choose Check AGY status to retry.</p>
          : quota.windows.map(({ window, remaining_fraction, reset_time }) => (
            <p key={window}>
              Gemini {window === "weekly" ? "weekly" : "5-hour"} quota remaining{" "}
              {remaining_fraction > 0 && remaining_fraction < 0.01 ? "less than 1%" : `${Math.floor(remaining_fraction * 100)}%`}.
              {reset_time
                ? <> Resets <time dateTime={reset_time}>{new Date(reset_time).toLocaleString()}</time>.</>
                : " AGY did not report a reset time."}
            </p>
          ))}
      </>;
  }
}

export function AgyInstallationCheck() {
  const [result, setResult] = useState<AgyInstallation>();
  const [error, setError] = useState("");
  const [checking, setChecking] = useState(false);
  const request = useRef<AbortController | null>(null);
  useEffect(() => () => request.current?.abort(), []);

  async function inspect() {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    setChecking(true);
    setError("");
    setResult(undefined);
    try {
      const installation = await inspectAgyInstallation(controller.signal);
      if (!controller.signal.aborted) setResult(installation);
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      request.current = null;
      if (!controller.signal.aborted) setChecking(false);
    }
  }
  return (
    <section aria-label="Google Antigravity">
      <h3>Google Antigravity (AGY)</h3>
      <p>Check the installed CLI version, saved sign-in and Gemini quota where supported. Using AGY for tasks also requires a compatible runtime and project verification.</p>
      <button type="button" disabled={checking} onClick={() => void inspect()}>
        {checking ? "Checking AGY…" : "Check AGY status"}
      </button>
      <div role="status">
        {result?.state === "unavailable" && <p>The service could not find or start <code>agy</code>. Check that the Antigravity CLI is installed and on the service’s PATH, then check again.</p>}
        {result?.state === "inspection_failed" && <p>LLMRelay could not read the AGY version. Run <code>agy --version</code> in a terminal, then check again.</p>}
        {result?.state === "installed" && <>
          <p>Installed version <strong>{result.version}</strong>.</p>
          {result.sign_in === "unchecked" && <p>This version and platform have no verified sign-in check.</p>}
          {result.sign_in === "cli_available" && <p>CLI sign-in available. AGY accepted the account check.</p>}
          {result.sign_in === "authentication_required" && <p>AGY requested authentication. Open <code>agy</code> in a terminal under the account running LLMRelay, complete sign-in there, then check again.</p>}
          {result.sign_in === "undetermined" && <p>LLMRelay could not confirm CLI sign-in. Check AGY in a terminal under the account running LLMRelay, then try again.</p>}
          <QuotaDetails quota={result.quota} />
          {result.runtime === "interactive_role_tools_observed" && <p>Verify and publish each TRIP worktree role in the project. For a Single agent writer, use gemini-4-neon-high at high effort in an isolated worktree. Verify and activate the profile in the project.</p>}
          {result.runtime === "interactive_candidate" && <p>This version is available for TRIP project verification. Single agent writing is awaiting release review.</p>}
          {result.runtime === "unqualified"
            ? <p>This release has no verified AGY runtime for this version on this platform. You can save profiles, but you cannot activate TRIP roles or a Single agent writer with this version, even when signed in. Use a supported CLI version or update LLMRelay when support is available.</p>
            : result.runtime === "interactive_role_tools_observed" || result.runtime === "interactive_candidate"
            ? <p>For an interactive qualification session, open <code>/mcp</code> in the managed terminal. Close the panel and return keyboard control after the LLMRelay tools appear. Folder trust applies to the displayed workspace.</p>
            : <p>In the macOS read-only session test, AGY lost access to its saved sign-in when LLMRelay protected Keychain files. Workflow roles still need verification inside LLMRelay.</p>}
        </>}
      </div>
      {error && <p role="alert">{error}</p>}
    </section>
  );
}
