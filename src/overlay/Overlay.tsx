// M0: static Listening ring. The other states, the card and the heart arrive in M3.
// Rust hides the whole window while paused, so there is no "paused" look here.
export function Overlay() {
  return <div className="dot" data-s="listening" role="img" aria-label="Tune is listening" />;
}
