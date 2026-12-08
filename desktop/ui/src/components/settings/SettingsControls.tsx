import { CheckIcon } from "../Icons";

export function SwitchRow({
  labelId,
  title,
  description,
  checked,
  onToggle,
}: {
  labelId: string;
  title: string;
  description: string;
  checked: boolean;
  onToggle: (next: boolean) => void;
}) {
  return (
    <div className="sm-setting-row">
      <div className="sm-setting-copy">
        <span id={labelId} className="sm-setting-title">{title}</span>
        <span className="sm-setting-desc">{description}</span>
      </div>
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        aria-labelledby={labelId}
        className={`sm-switch${checked ? " sm-switch--checked" : ""}`}
        onClick={() => onToggle(!checked)}
      >
        <span className="sm-switch-thumb" aria-hidden="true">
          {checked && <CheckIcon size={12} strokeWidth={2.5} />}
        </span>
      </button>
    </div>
  );
}

export function SegmentedControl<T extends string>({
  labelId,
  title,
  description,
  value,
  options,
  onChange,
}: {
  labelId: string;
  title: string;
  description: string;
  value: T;
  options: readonly { readonly value: T; readonly label: string }[];
  onChange: (next: T) => void;
}) {
  return (
    <div className="sm-setting-row">
      <div className="sm-setting-copy">
        <span id={labelId} className="sm-setting-title">{title}</span>
        <span className="sm-setting-desc">{description}</span>
      </div>
      <div className="sm-segmented" role="radiogroup" aria-labelledby={labelId}>
        {options.map((option) => {
          const active = value === option.value;
          return (
            <button
              key={option.value}
              type="button"
              role="radio"
              aria-checked={active}
              className={`sm-segmented-btn${active ? " sm-segmented-btn--active" : ""}`}
              onClick={() => onChange(option.value)}
            >
              {active && <CheckIcon size={12} strokeWidth={2.4} />}
              {option.label}
            </button>
          );
        })}
      </div>
    </div>
  );
}
