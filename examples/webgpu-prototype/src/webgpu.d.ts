// TypeScript's DOM library has the WebGPU interfaces without the flag namespaces.
declare const GPUBufferUsage: Record<'MAP_READ' | 'COPY_DST' | 'INDEX' | 'VERTEX' | 'UNIFORM' | 'STORAGE' | 'COPY_SRC', number>;
declare const GPUMapMode: Record<'READ', number>;
declare const GPUShaderStage: Record<'VERTEX' | 'FRAGMENT', number>;
declare const GPUTextureUsage: Record<'RENDER_ATTACHMENT' | 'TEXTURE_BINDING' | 'COPY_SRC' | 'COPY_DST', number>
  & { TRANSIENT_ATTACHMENT?: number };
