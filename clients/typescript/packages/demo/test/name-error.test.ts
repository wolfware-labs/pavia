import { StatusCode } from "@pavia/client";
import { describe, expect, it } from "vitest";
import { GreetingHelloError, type NameError } from "../src/contract.js";
import { reason } from "../src/name-error.js";

function refusal(detail: NameError | undefined, message = "refused"): GreetingHelloError {
  return new GreetingHelloError(StatusCode.INVALID_ARGUMENT, message, { detail });
}

describe("reason", () => {
  it("asks for a name when the server says it is empty", () => {
    expect(reason(refusal({ kind: "Empty" }))).toBe("Type a name first: the name is empty.");
  });

  it("gives the limit when the server says the name is too long", () => {
    expect(reason(refusal({ kind: "TooLong", value: { max: 40 } }))).toBe(
      "That name is too long: at most 40 characters.",
    );
  });

  it("falls back to the server's message when it sent no detail", () => {
    expect(reason(refusal(undefined, "the server says no"))).toBe("the server says no");
  });
});
