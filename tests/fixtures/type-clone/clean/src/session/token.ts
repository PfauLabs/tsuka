interface Tag {
  code: string;
}

export interface SessionToken {
  readonly id: string;
  subject: string;
  issuer: string;
  expiresAt: number;
  tag: Tag;
}

export interface MutableRecord {
  id: string;
  subject: string;
  issuer: string;
  expiresAt: number;
  active: boolean;
}
