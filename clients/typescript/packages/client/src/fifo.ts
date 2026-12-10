/**
 * A first-in, first-out queue whose {@link shift} takes constant time on average: a read index
 * over an array, which drops the items already taken once they are half of it. `Array.shift`
 * moves every item left behind, so draining a long queue with it takes time quadratic in its length.
 */
export class Fifo<T> {
  private readonly items: T[] = [];
  private head = 0;

  /** How many items wait. */
  get length(): number {
    return this.items.length - this.head;
  }

  /** Adds `item` at the back. */
  push(item: T): void {
    this.items.push(item);
  }

  /** Takes the front item, or `undefined` when none waits. */
  shift(): T | undefined {
    if (this.head === this.items.length) return undefined;
    const item = this.items[this.head] as T;
    this.head++;
    if (this.head * 2 >= this.items.length) {
      this.items.splice(0, this.head);
      this.head = 0;
    }
    return item;
  }

  /** Whether any waiting item satisfies `test`. */
  some(test: (item: T) => boolean): boolean {
    for (let index = this.head; index < this.items.length; index++) {
      if (test(this.items[index] as T)) return true;
    }
    return false;
  }

  /** Keeps only the waiting items `keep` returns true for, in their order. */
  retain(keep: (item: T) => boolean): void {
    let kept = 0;
    for (let index = this.head; index < this.items.length; index++) {
      const item = this.items[index] as T;
      if (keep(item)) this.items[kept++] = item;
    }
    this.items.length = kept;
    this.head = 0;
  }

  /** Drops every item that waits. */
  clear(): void {
    this.items.length = 0;
    this.head = 0;
  }
}
