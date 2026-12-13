import { describe, expect, it } from "vitest";
import { dropOldest, MAX_LINES } from "../src/list.js";

interface FakeList {
  childElementCount: number;
  readonly firstElementChild: { remove(): void } | null;
  removed: number;
}

function fakeList(count: number): FakeList {
  return {
    childElementCount: count,
    removed: 0,
    get firstElementChild() {
      return this.childElementCount === 0
        ? null
        : {
            remove: () => {
              this.childElementCount -= 1;
              this.removed += 1;
            },
          };
    },
  };
}

describe("dropOldest", () => {
  it("removes the first children until only max remain", () => {
    const list = fakeList(5);
    dropOldest(list, 2);
    expect([list.childElementCount, list.removed]).toEqual([2, 3]);
  });

  it("removes nothing from a list at or under max", () => {
    const list = fakeList(2);
    dropOldest(list, 2);
    expect(list.removed).toBe(0);
  });

  it("removes one child when a line is appended to a full list", () => {
    const list = fakeList(MAX_LINES + 1);
    dropOldest(list);
    expect([MAX_LINES, list.childElementCount, list.removed]).toEqual([200, 200, 1]);
  });
});
