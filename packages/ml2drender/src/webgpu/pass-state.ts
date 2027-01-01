/** State belongs to one render pass, including when a composite interrupts a layer. */
export class PassState {
  readonly pass: GPURenderPassEncoder;
  #pipeline?: GPURenderPipeline;
  #vertex?: GPUBuffer;
  #groups: GPUBindGroup[] = [];
  #mark = 0;
  #left = -1;
  #top = -1;
  #right = -1;
  #bottom = -1;

  constructor(pass: GPURenderPassEncoder) { this.pass = pass; }

  /** An inline composite overwrites the pipeline and scissor, but leaves stencil and vertex bindings intact. */
  afterComposite() {
    this.#pipeline = undefined;
    this.#left = -1;
  }

  pipeline(next: GPURenderPipeline) {
    if (this.#pipeline !== next) this.pass.setPipeline(this.#pipeline = next);
  }

  vertex(buffer: GPUBuffer) {
    if (this.#vertex !== buffer) this.pass.setVertexBuffer(0, this.#vertex = buffer);
  }

  /** Group zero has a dynamic offset and must be set on every draw. */
  bind(slot: 1 | 2 | 3, group: GPUBindGroup) {
    if (this.#groups[slot] !== group) this.pass.setBindGroup(slot, this.#groups[slot] = group);
  }

  stencil(mark: number) {
    if (this.#mark !== mark) this.pass.setStencilReference(this.#mark = mark);
  }

  scissor(left: number, top: number, right: number, bottom: number) {
    if (this.#left === left && this.#top === top && this.#right === right && this.#bottom === bottom) return;
    this.pass.setScissorRect(left, top, right - left, bottom - top);
    this.#left = left;
    this.#top = top;
    this.#right = right;
    this.#bottom = bottom;
  }
}
