// Low-latency ring-buffer AudioWorkletProcessor for 48 kHz WebSDR PCM streaming
class SdrAudioProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this.capacity = 48000; // 1 second ring buffer
    this.buffer = new Float32Array(this.capacity);
    this.readIdx = 0;
    this.writeIdx = 0;
    this.available = 0;
    this.started = false;
    this.prebuffer = 1440; // ~30 ms ultra-snappy jitter buffer

    this.port.onmessage = (event) => {
      const samples = event.data;
      if (!(samples instanceof Float32Array)) return;
      for (let i = 0; i < samples.length; i++) {
        if (this.available >= this.capacity) {
          // Drop oldest samples on overflow to keep latency tight
          this.readIdx = (this.readIdx + 1) % this.capacity;
          this.available--;
        }
        this.buffer[this.writeIdx] = samples[i];
        this.writeIdx = (this.writeIdx + 1) % this.capacity;
        this.available++;
      }
      // Trim excess drift if buffer grows beyond ~250 ms (keeps tuning response snappy & DAB+ clean)
      const maxTarget = 12000;
      if (this.available > maxTarget) {
        const skip = this.available - 4800;
        this.readIdx = (this.readIdx + skip) % this.capacity;
        this.available -= skip;
      }
    };
  }

  process(_inputs, outputs) {
    const out = outputs[0][0];
    if (!out) return true;

    if (!this.started) {
      if (this.available < this.prebuffer) {
        out.fill(0);
        return true;
      }
      this.started = true;
    }

    for (let i = 0; i < out.length; i++) {
      if (this.available > 0) {
        out[i] = this.buffer[this.readIdx];
        this.readIdx = (this.readIdx + 1) % this.capacity;
        this.available--;
      } else {
        out[i] = 0;
        this.started = false;
      }
    }
    return true;
  }
}

registerProcessor('sdr-audio-processor', SdrAudioProcessor);
