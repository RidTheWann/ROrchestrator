// Hands the sound of the microphone to agent-voice.js. Audio code has to be a file of its own.
registerProcessor("tap", class extends AudioWorkletProcessor {
  constructor() { super(); this.all = new Float32Array(1024); this.n = 0; }
  process([[sound]]) {
    if (sound) for (const s of sound) { this.all[this.n++] = s; if (this.n === 1024) { this.port.postMessage(this.all.slice()); this.n = 0; } }
    return true;
  }
});
