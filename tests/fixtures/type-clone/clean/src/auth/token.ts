interface Tag {
  code: string;
}

export interface AuthToken {
  readonly id: string;
  subject: string;
  issuer: string;
  expiresAt: number;
  tag: Tag;
}

export interface LocalView {
  a: string;
  b: string;
  c: number;
  d: boolean;
  e: string;
}

export type LocalViewCopy = {
  a: string;
  b: string;
  c: number;
  d: boolean;
  e: string;
};
