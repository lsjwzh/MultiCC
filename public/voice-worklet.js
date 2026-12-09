// AudioWorklet: downsample mic audio to mono PCM16 at a target rate, batch into
// ~80ms fixed-size Int16Array frames (~12.5 fps instead of ~375 fps at 48kHz),
// and post chunks back to the main thread for streaming to the ASR server.
// processorOptions: { targetRate }  (the AudioContext runs at sampleRate, often 48000)
class PCM16Downsampler extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const processorOptions = (options && options.processorOptions) || {};
    this.targetRate = processorOptions.targetRate || 16000;
    this.ratio = sampleRate / this.targetRate;   // sampleRate is a global in the worklet scope
    this._pos = 0;                                // fractional read position for resampling
    this.frameSamples = Math.max(1, Math.round(this.targetRate * 0.08)); // 80ms (1280 @ 16kHz = 2560B)
    this._buf = new Int16Array(this.frameSamples);
    this._bufOffset = 0;

    this.port.onmessage = (event) => {
      const msg = event && event.data;
      if (msg && msg.type === 'flush') {
        this._flush();
      }
    };
  }

  _flush() {
    if (this._bufOffset > 0) {
      const tail = this._buf.slice(0, this._bufOffset);
      this._bufOffset = 0;
      this.port.postMessage(tail, [tail.buffer]);
    }
    this.port.postMessage({ type: 'flushed' });
  }

  process(inputs) {
    const input = inputs[0];
    if (!input || input.length === 0 || !input[0]) return true;
    const ch = input[0];                          // mono (first channel)
    // Linear-decimation resample from sampleRate → targetRate, batched into 80ms frames.
    while (this._pos < ch.length) {
      const i = Math.floor(this._pos);
      let s = ch[i];
      // clamp + convert float[-1,1] → int16
      if (s > 1) s = 1;
      else if (s < -1) s = -1;
      this._buf[this._bufOffset++] = s < 0 ? s * 0x8000 : s * 0x7fff;
      this._pos += this.ratio;
      if (this._bufOffset >= this.frameSamples) {
        const frame = this._buf;
        this._buf = new Int16Array(this.frameSamples);
        this._bufOffset = 0;
        this.port.postMessage(frame, [frame.buffer]); // transfer, no copy
      }
    }
    this._pos -= ch.length;                        // carry fractional remainder to next block
    return true;
  }
}

registerProcessor('pcm16-downsampler', PCM16Downsampler);
