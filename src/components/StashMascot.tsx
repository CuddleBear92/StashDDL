import jumpOnce from "../assets/mascot/jump-once.webp";
import waitingLoop from "../assets/mascot/waiting-loop.webp";
import waitingStill from "../assets/mascot/waiting.webp";
import disappointedStill from "../assets/mascot/disappointed.webp";

/** Decorative; the UI next to the mascot owns all status text. */
export function StashMascot({ mood = "waiting" }: { mood?: "waiting" | "finishing" | "disappointed" }) {
  return <picture className="stash-mascot" aria-hidden="true">
    {mood !== "disappointed" && <source media="(prefers-reduced-motion: no-preference)" srcSet={mood === "finishing" ? jumpOnce : waitingLoop} />}
    <img src={mood === "disappointed" ? disappointedStill : waitingStill} width={108} height={117} alt="" />
  </picture>;
}
