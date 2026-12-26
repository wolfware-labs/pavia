export function windowsCaseOutcome({ platform, code, expected, env }) {
  if (platform !== "win32" || (expected && !expected.includes(code))) return "throw";
  const required = env.PAVIA_REQUIRE_WINDOWS_CASES;
  if (required === undefined) return "skip";
  if (required !== "1") throw new Error("PAVIA_REQUIRE_WINDOWS_CASES must be 1 or unset");
  return "fail";
}
