export const auroraMotion={running:1800,waiting:3000,spin:1200,sweep:1200} as const;

export const auroraIntensity={
  subtle:{glow:0.26,scale:1.55,ripple:1.75},
  strong:{glow:0.46,scale:1.85,ripple:2}
} as const;
export type AuroraIntensity=keyof typeof auroraIntensity;
