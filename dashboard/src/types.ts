export type Session = {
  setup: boolean
  owner: boolean
  email: string | null
  maxBytes: number
  github: boolean
  oidc: string | null
  oidcSession: boolean
  passwordLogin: boolean
  passwordManaged: boolean
  canSetPassword: boolean
}

export type Site = {
  title: string
  author: string
  description: string
  accentColor: string
  avatar: string
  authorUrl: string
  github: string
  twitter: string
  mapProjection: 'mercator' | 'globe'
  comments: boolean
  mapStyle: string
  regionAccent: 'system' | 'photo'
  regionLabels: 'edge' | 'floating'
  icp: string
  police: string
  scanMinutes: number
  thumbSize: number
  quality: number
}

export type StorageConfig = {
  driver: 'local' | 's3'
  prefix: string
  bucket: string
  endpoint: string
  region: string
  accessKey: string
  secretKey: string
  virtualHost: boolean
}

export type OidcSettings = {
  managed: boolean
  enabled: boolean
  name: string
  issuer: string
  clientId: string
  hasSecret: boolean
  callbackUrl: string
  subject: string | null
}
export type Settings = { site: Site, storage: StorageConfig, oidc: OidcSettings, origin: string, localRoot: string }
export type Summary = {
  visible: number
  removed: number
  missing: number
  size: number
  comments: number
  views: number
  reactions: number
  tags: string[]
  cameras: string[]
  lenses: string[]
}

export type LibraryStatus = 'visible' | 'removed' | 'missing'
export type Page = LibraryStatus | 'jobs' | 'settings' | 'comments'

export type Photo = {
  id: string
  title: string
  description: string
  tags: string[]
  status: LibraryStatus
  dateTaken: string
  originalUrl: string
  thumbnailUrl: string
  size: number
  width: number
  height: number
  format: string
  s3Key: string
  exif: {
    Make?: string
    Model?: string
    LensModel?: string
    FNumber?: number
    ISO?: number
    ExposureTime?: string | number
    FocalLength?: string
  } | null
  location: { latitude: number, longitude: number } | null
  video?: { type: 'live-photo' | 'motion-photo' }
  views: number
  reactions: number
  comments: number
  isHDR: boolean
}

export type Photos = { items: Photo[], more: boolean }
export type Job = {
  id: string
  kind: 'upload' | 'process' | 'sync' | 'delete' | 'rebuild'
  uploadId?: string
  hasFiles: boolean
  state: 'queued' | 'running' | 'done' | 'failed'
  done: number
  total: number
  failed: number
  message: string
  created: number
  updated: number
}

export type JobFile = {
  idx: number
  key: string
  state: 'queued' | 'storing' | 'stored' | 'processing' | 'saving' | 'done' | 'failed'
  error: string | null
  updated: number
}

export type CommentRow = {
  id: string
  photoId: string
  content: string
  userId: string
  createdAt: string
  title: string
  parentId: string | null
}
export type Comments = {
  comments: CommentRow[]
  users: Record<string, { name: string, image: string | null }>
  relations: Record<string, CommentRow>
  nextCursor: string | null
}
