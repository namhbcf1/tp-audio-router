use tp_audio_router::dsp::{VoiceChain, VoiceDspParams, VoiceTone, VoiceLeveler, NoiseGate, MicPreset, FRAME};
fn main() {
    let sr = 48000.0f32;
    let mut params = VoiceDspParams { preset: MicPreset::Noisy, noise_gate: NoiseGate::Light, tone: VoiceTone::Warm, leveler: VoiceLeveler::Broadcast, gain_db: 12.0, voice_only: true, vad_threshold: 0.35 };
    // 1) voiced harmonic signal (sawtooth-like with harmonics 120..1800 Hz) for 1 s -> measure VAD & output
    let mut chain = VoiceChain::new(params);
    let mut voiced = vec![0.0f32; 48000];
    for i in 0..48000 {
        let t = i as f32 / sr;
        let mut v = 0.0;
        for h in 1..=12 { v += (2.0 * std::f32::consts::PI * 150.0 * h as f32 * t).sin() / h as f32; }
        voiced[i] = v * 0.12;
    }
    let mut out = voiced.clone();
    let mut f = 0; let mut vads = vec![]; let mut opens = 0;
    while f + FRAME <= out.len() { let mut fr: [f32;FRAME] = out[f..f+FRAME].try_into().unwrap(); let tel = chain.process_frame(&mut fr, params); out[f..f+FRAME].copy_from_slice(&fr); vads.push(tel.vad); if tel.voice_open {opens+=1;} f+=FRAME; }
    let rms_out = (out.iter().map(|x| x*x).sum::<f32>()/out.len() as f32).sqrt();
    let rms_in = (voiced.iter().map(|x| x*x).sum::<f32>()/voiced.len() as f32).sqrt();
    println!("voiced: frames={} open={} vad_avg={:.2} rms_in={:.4} rms_out={:.4}", vads.len(), opens, vads.iter().sum::<f32>()/vads.len() as f32, rms_in, rms_out);
    // 2) clap-like bursts: sharp impulses with exponential decay every 0.4 s, no harmonic content
    let mut chain2 = VoiceChain::new(params);
    let mut clap = vec![0.0f32; 48000];
    for i in 0..48000 {
        let t = i as f32 / sr;
        let phase = t % 0.4;
        if phase < 0.02 { clap[i] = (0.9 * (-phase/0.003).exp()) * ((i as f32 * 0.9).sin()); }
    }
    let mut out2 = clap.clone(); let mut vads2 = vec![]; let mut opens2 = 0; let mut dbg2=vec![]; f=0;
    while f + FRAME <= out2.len() { let mut fr: [f32;FRAME] = out2[f..f+FRAME].try_into().unwrap(); let tel = chain2.process_frame(&mut fr, params); let fpk = fr.iter().map(|x| x.abs()).fold(0.0f32, f32::max); out2[f..f+FRAME].copy_from_slice(&fr); vads2.push(tel.vad); dbg2.push(format!("{:.2}/{}/in{:.3}/out{:.3}", tel.vad, if tel.voice_open {1} else {0}, (clap[f..f+FRAME].iter().map(|x| x*x).sum::<f32>()/FRAME as f32).sqrt(), fpk)); if tel.voice_open {opens2+=1;} f+=FRAME; }
    let rms_c_in = (clap.iter().map(|x| x*x).sum::<f32>()/clap.len() as f32).sqrt();
    let rms_c_out = (out2.iter().map(|x| x*x).sum::<f32>()/out2.len() as f32).sqrt();
    let peak_c_out = out2.iter().map(|x| x.abs()).fold(0.0f32, f32::max);
    println!("clap: frames={} open={} vad_avg={:.2} rms_in={:.4} rms_out={:.4} peak_out={:.4}", vads2.len(), opens2, vads2.iter().sum::<f32>()/vads2.len() as f32, rms_c_in, rms_c_out, peak_c_out); for (i,d) in dbg2.iter().enumerate().take(20){ print!("{}:{} ",i,d); } println!();
    // 3) pure noise (his noise) no voice
    let mut chain3 = VoiceChain::new(params);
    let mut noise = vec![0.0f32; 48000];
    let mut seed = 12345u32;
    for i in 0..48000 { seed = seed.wrapping_mul(1103515245).wrapping_add(12345); let r = ((seed >> 16) & 0x7fff) as f32 / 32768.0 - 0.5; noise[i] = r * 0.06; }
    let mut out3 = noise.clone(); let mut opens3=0; let mut vads3=vec![]; f=0;
    while f + FRAME <= out3.len() { let mut fr: [f32;FRAME] = out3[f..f+FRAME].try_into().unwrap(); let tel = chain3.process_frame(&mut fr, params); out3[f..f+FRAME].copy_from_slice(&fr); vads3.push(tel.vad); if tel.voice_open {opens3+=1;} f+=FRAME; }
    let rms_n_in = (noise.iter().map(|x| x*x).sum::<f32>()/noise.len() as f32).sqrt();
    let rms_n_out = (out3.iter().map(|x| x*x).sum::<f32>()/out3.len() as f32).sqrt();
    println!("noise: frames={} open={} vad_avg={:.2} rms_in={:.4} rms_out={:.4}", vads3.len(), opens3, vads3.iter().sum::<f32>()/vads3.len() as f32, rms_n_in, rms_n_out);
}

