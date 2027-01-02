import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { effectScope, nextTick, type EffectScope } from 'vue'
import { useSessionStore } from '@/stores/sessionStore'
import { useViewStore } from '@/stores/viewStore'
import { PhotoStatus, type PhotoPair } from '@/types'
import { useCompareExit } from './useCompareExit'

vi.mock('@/services/tauriCommands', () => ({
  saveProgress: vi.fn(async () => {}),
  clearProgress: vi.fn(async () => {}),
}))

function pair(id: string, status: PhotoStatus = PhotoStatus.Unprocessed): PhotoPair {
  return {
    id,
    jpgPath: `/photos/${id}.JPG`,
    rawPath: null,
    rawFormat: null,
    status,
    thumbnailPath: null,
    dominantColor: null,
    source: 'jpg',
    xmpPaths: [],
    captureTime: null,
    isArchivedPick: false,
  }
}

let scope: EffectScope

/** A session of `pairs` on the photo at `index`, staying put after a mark */
function setUp(pairs: PhotoPair[], index = 0) {
  const session = useSessionStore()
  const view = useViewStore()
  session.pairs = pairs
  session.currentIndex = index
  view.stayAfterMark = true
  scope.run(() => useCompareExit())
  return { session, view }
}

beforeEach(() => {
  vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {} })
  vi.useFakeTimers()
  setActivePinia(createPinia())
  scope = effectScope()
})

afterEach(() => {
  scope.stop()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe('useCompareExit', () => {
  it('lets a photo already marked for deletion be compared', async () => {
    const { session, view } = setUp([pair('a', PhotoStatus.Deleted), pair('b')])

    view.toggleCompare(session.currentIndex)
    await nextTick()

    expect(view.compareMode).toBe(true)
    expect(view.toastVisible).toBe(false)
  })

  it('keeps comparing when a photo already marked for deletion becomes the base', async () => {
    const { session, view } = setUp([pair('a'), pair('b', PhotoStatus.Deleted)])
    view.toggleCompare(0)
    await nextTick()
    session.goTo(1)

    view.swapCompare(session.currentIndex)
    await nextTick()

    expect(view.compareMode).toBe(true)
    expect(view.compareIndex).toBe(1)
  })

  it('leaves compare and says why when the base is marked for deletion', async () => {
    const { session, view } = setUp([pair('a'), pair('b')])
    view.toggleCompare(session.currentIndex)
    await nextTick()

    session.markDelete()
    await nextTick()

    expect(view.compareMode).toBe(false)
    expect(view.toastMessage).toBe('基准图已被标记删除，已退出对比模式')
  })

  it('leaves compare when a rejected base is restored and then rejected again', async () => {
    const { session, view } = setUp([pair('a', PhotoStatus.Deleted), pair('b')])
    view.toggleCompare(session.currentIndex)
    await nextTick()

    session.markDelete()
    await nextTick()
    expect(view.compareMode).toBe(true)

    session.markDelete()
    await nextTick()
    expect(view.compareMode).toBe(false)
  })

  it('keeps comparing when the other photo is marked for deletion', async () => {
    const { session, view } = setUp([pair('a'), pair('b')])
    view.toggleCompare(0)
    session.goTo(1)
    await nextTick()

    session.markDelete()
    await nextTick()

    expect(view.compareMode).toBe(true)
  })
})
