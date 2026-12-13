/** Tracks async work so responses from an older request can be ignored. */
export class RequestGeneration {
  private generation = 0

  next(): number {
    return ++this.generation
  }

  invalidate(): void {
    this.generation++
  }

  current(): number {
    return this.generation
  }

  isCurrent(generation: number): boolean {
    return generation === this.generation
  }
}
