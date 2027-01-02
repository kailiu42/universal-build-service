import { Monitor, Moon, Sun } from "lucide-react";
import { Button } from "../components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "../components/ui/dropdown-menu";
import { useTheme } from "./themeContext";

const options = {
  system: { label: "System", icon: Monitor },
  dark: { label: "Dark", icon: Moon },
  light: { label: "Light", icon: Sun },
};
const menuOptions = Object.entries(options);

export function ThemeMenu() {
  const { preference, selectPreference } = useTheme();
  const Icon = options[preference].icon;

  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        aria-label="Theme"
        render={<Button variant="ghost" size="icon" />}
      >
        <Icon aria-hidden="true" />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuRadioGroup
          aria-label="Theme"
          value={preference}
          onValueChange={selectPreference}
        >
          {menuOptions.map(([value, { label, icon: OptionIcon }]) => (
            <DropdownMenuRadioItem key={value} value={value} closeOnClick>
              <OptionIcon aria-hidden="true" />
              {label}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
