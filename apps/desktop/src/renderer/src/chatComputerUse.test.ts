import { describe, expect, it } from 'vitest'

import {
  CHAT_COMPUTER_SCREENSHOT_NOTE,
  chatComputerAction,
  chatComputerTool,
  describeChatComputerAction,
  dropOldComputerScreenshots
} from './chatComputerUse'
import { isHostMediaContext } from './chatDisplay'
import type { Message } from './types'

function call(args: unknown): { id: string; name: string; arguments: string } {
  return { id: 'c1', name: 'computer_use', arguments: JSON.stringify(args) }
}

function screenshot(id: string): Message {
  return {
    id,
    role: 'user',
    content: [
      { type: 'text', text: CHAT_COMPUTER_SCREENSHOT_NOTE },
      { type: 'brazier_blob', brazier_blob: { sha256: id, mime_type: 'image/png', name: 's.png' } }
    ]
  } as Message
}

describe('chat computer use', () => {
  it('offers a screenshot action and none of Computer mode’s loop actions', () => {
    const tool = chatComputerTool('browser')
    const properties = (tool.function.parameters as { properties: Record<string, { enum?: string[] }> })
      .properties
    expect(properties.action.enum).toContain('screenshot')
    expect(properties.action.enum).toContain('visit_url')
    expect(properties.action.enum).not.toContain('terminate')
    expect(properties.action.enum).not.toContain('ask_user_question')
    expect(properties).not.toHaveProperty('response')
    expect(chatComputerTool('desktop').function.parameters).not.toEqual(tool.function.parameters)
  })

  it('reads a call into one action', () => {
    expect(chatComputerAction(call({ action: 'screenshot' }))).toEqual({ type: 'screenshot' })
    expect(chatComputerAction(call({ action: 'left_click', coordinate: [500, 250] }))).toEqual({
      type: 'left_click',
      x: 500,
      y: 250
    })
    expect(chatComputerAction(call({ action: 'terminate' })).type).toBe('error')
    expect(
      chatComputerAction({ id: 'c1', name: 'computer_use', arguments: 'not json' }).type
    ).toBe('error')
  })

  it('describes an action for the person approving it', () => {
    expect(describeChatComputerAction({ type: 'left_click', x: 500, y: 250 })).toBe(
      'Click at 50% across, 25% down'
    )
    expect(describeChatComputerAction({ type: 'type', text: 'hello\nthere' })).toBe(
      'Type “hello there”'
    )
    expect(describeChatComputerAction({ type: 'keypress', keys: ['Ctrl', 'L'] })).toBe(
      'Press Ctrl + L'
    )
  })

  it('keeps the screenshot message out of the person’s own messages', () => {
    const tool = { id: 't', role: 'tool', content: 'Done.' } as Message
    expect(isHostMediaContext(screenshot('a'), tool)).toBe(true)
  })

  it('sends only the latest screenshots', () => {
    const messages = ['a', 'b', 'c', 'd', 'e'].map(screenshot)
    const sent = dropOldComputerScreenshots(messages)
    expect(sent.map((message) => typeof message.content === 'string')).toEqual([
      true,
      true,
      false,
      false,
      false
    ])
    expect(messages.every((message) => typeof message.content !== 'string')).toBe(true)
  })
})
