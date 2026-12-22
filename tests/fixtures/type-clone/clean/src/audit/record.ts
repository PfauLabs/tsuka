export interface ReadonlyRecord {
  readonly id: string;
  subject: string;
  issuer: string;
  expiresAt: number;
  active: boolean;
}
