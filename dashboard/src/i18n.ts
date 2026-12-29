import en from './en.json'
import zh from './zh-CN.json'

export type Message = keyof typeof en
export const locale = localStorage.getItem('kura.locale') || (navigator.language.startsWith('zh') ? 'zh-CN' : 'en')
const messages: typeof en = locale === 'zh-CN' ? zh : en
document.documentElement.lang = locale

export function t(key: Message, n?: number) {
  const value = messages[key]
  return n === undefined ? value : value.replace('{n}', n.toLocaleString(locale))
}
export function errorText(code: string) {
  const key = `error.${code}`
  return t(Object.hasOwn(messages, key) ? (key as Message) : 'error.internal')
}
export function switchLocale() {
  localStorage.setItem('kura.locale', locale === 'zh-CN' ? 'en' : 'zh-CN')
  window.location.reload()
}
export function bytes(value: number) {
  const index = Math.max(0, Math.min(4, Math.floor(Math.log2(value || 1) / 10)))
  return `${(value / 1024 ** index).toLocaleString(locale, { maximumFractionDigits: 1 })} ${
    ['B', 'KB', 'MB', 'GB', 'TB'][index]
  }`
}
const stamp = new Intl.DateTimeFormat(locale, {
  year: 'numeric',
  month: 'short',
  day: 'numeric',
  hour: '2-digit',
  minute: '2-digit',
})
export const date = (d: string | number) => stamp.format(new Date(typeof d === 'number' ? d * 1000 : d))
export function tags(input: string) {
  return Array.from(
    new Set(
      input
        .split(/[,，]/u)
        .map(s => s.trim())
        .filter(Boolean),
    ),
  )
}
