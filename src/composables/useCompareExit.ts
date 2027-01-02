// ============================================================
// Sift - Leaving Compare When Its Base Is Rejected
// Marking the base photo for deletion while comparing ends the comparison.
// A base that was already marked when it was picked stays: looking again at
// a rejected photo next to another is a normal way to change one's mind.
// ============================================================

import { watch } from 'vue'
import { useSessionStore } from '@/stores/sessionStore'
import { useViewStore } from '@/stores/viewStore'
import { PhotoStatus } from '@/types'

export function useCompareExit(): void {
  const session = useSessionStore()
  const view = useViewStore()

  const base = () =>
    view.compareMode && view.compareIndex !== null ? session.pairs[view.compareIndex] : undefined

  watch(
    [() => base()?.id, () => base()?.status],
    ([id, status], [previousId]) => {
      // A new base (compare opened, panes swapped) was not marked just now
      if (id !== previousId || status !== PhotoStatus.Deleted) return
      view.exitCompare()
      view.showToast('基准图已被标记删除，已退出对比模式', 'info')
    },
    // After the mark toast (a 'pre' watcher), so this explanation is the one shown
    { flush: 'post' },
  )
}
