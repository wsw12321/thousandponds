import { CSPProvider } from '@base-ui/react/csp-provider'
import { Select as Base } from '@base-ui/react/select'
import { Check, ChevronDown, Search, X } from 'lucide-react'
import { memo, useRef } from 'react'
import './select.css'

type Option = {
  label: string
  value: string
  disabled?: boolean
  group?: string
}

type SelectProps = {
  label: string
  value: string
  options: readonly Option[]
  onChange: (value: string) => void
  searchable?: boolean
  searchLabel?: string
  disabled?: boolean
  required?: boolean
  className?: string
  title?: string
}

// Polling produces new arrays even when all labels, values and permissions are unchanged.
const OptionRow = memo(function OptionRow({ value, label, disabled }: Option) {
  return (
    <Base.Item
      value={value} data-value={value} disabled={disabled} className="select-option"
      label={label === value ? label : label + '\n' + value}
    >
      <Base.ItemText>{label}</Base.ItemText>
      <Base.ItemIndicator><Check size={16} /></Base.ItemIndicator>
    </Base.Item>
  )
})

function Options({ options }: Pick<SelectProps, 'options'>) {
  const groups = new Map<string | undefined, Option[]>()
  for (const option of options) {
    const group = groups.get(option.group)
    if (group) group.push(option)
    else groups.set(option.group, [option])
  }
  return Array.from(groups, ([group, choices]) => {
    const rows = choices.map((option) => <OptionRow key={option.value} {...option} />)
    return group ? (
      <Base.Group key={group}>
        <Base.GroupLabel className="select-group">{group}</Base.GroupLabel>
        {rows}
      </Base.Group>
    ) : rows
  })
}

function matches(text: string, query: string) {
  return text.toLowerCase().includes(query.toLowerCase())
}

export function Select({
  label, value, options, onChange, searchable = options.length >= 10, searchLabel = '筛选' + label,
  disabled, required, className = '', title,
}: SelectProps) {
  // A modal <dialog> makes portals in document.body inert. Keep the list in its top layer.
  const container = useRef<HTMLElement | null>(null)
  const composing = useRef(false)
  const control = (
    <Base.Root
      items={options} value={value} disabled={disabled} required={required}
      onValueChange={(next, event) => {
        // Closed-trigger typeahead, autofill and option removal must never change an authorization.
        if (event.reason === 'item-press' && next !== null && next !== value) onChange(next)
      }}
    >
      <Base.Trigger
        ref={(button) => { container.current = button?.closest('dialog') ?? document.body }}
        className={('select-trigger ' + className).trim()}
        type="button" aria-label={label} title={title} data-value={value}
      >
        <Base.Value className="cut" />
        <ChevronDown size={15} />
      </Base.Trigger>
      <Base.Portal container={container} className="select-portal">
        <Base.Positioner
          className="select-position" positionMethod="fixed" alignItemWithTrigger={false}
          align="start" sideOffset={5} collisionPadding={10}
        >
          <Base.Popup className="select-popup" aria-label={searchable ? label : undefined}>
            {searchable && (
              <div className="select-search">
                <Search size={15} />
                <Base.Input
                  aria-label={searchLabel} placeholder="输入关键词筛选…"
                  onCompositionStart={() => { composing.current = true }}
                  onCompositionEnd={() => { composing.current = false }}
                  onBlur={() => { composing.current = false }}
                  onKeyDown={(e) => {
                    if (composing.current || e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) {
                      e.preventBaseUIHandler()
                      e.stopPropagation()
                    }
                  }}
                />
                <Base.Clear type="button" className="icon" aria-hidden={false} aria-label="清空筛选">
                  <X size={15} />
                </Base.Clear>
              </div>
            )}
            <Base.List className="select-list" aria-label={label}><Options options={options} /></Base.List>
            {searchable && <Base.Empty className="select-empty">没有匹配的选项，请换个关键词。</Base.Empty>}
          </Base.Popup>
        </Base.Positioner>
      </Base.Portal>
    </Base.Root>
  )
  return (
    <CSPProvider disableStyleElements>
      {searchable ? <Base.FilterProvider filter={matches} autoHighlight>{control}</Base.FilterProvider> : control}
    </CSPProvider>
  )
}
