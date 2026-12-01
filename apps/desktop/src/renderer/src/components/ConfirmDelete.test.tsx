import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { ConfirmDelete } from './ConfirmDelete'

describe('ConfirmDelete', () => {
  it('starts unarmed, named for what it deletes', () => {
    const html = renderToStaticMarkup(
      <ConfirmDelete label="Delete this session" className="x" onConfirm={() => undefined} />
    )
    expect(html).toContain('aria-label="Delete this session"')
    expect(html).toContain('class="x"')
    expect(html).not.toContain('Delete?')
  })
})
