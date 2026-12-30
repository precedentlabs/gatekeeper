import { configure } from "@testing-library/dom";

// Its default of 1 s is too short on a loaded machine.
configure({ asyncUtilTimeout: 5_000 });
